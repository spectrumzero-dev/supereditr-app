//! Linux: the platform interface for Wayland desktops.
//!
//! Work that is the same on any Wayland desktop (accessibility, the clipboard, app profiles, the
//! log) lives here. What only the compositor can do (window identity, focus, placing the panel,
//! sending keys) goes through the [`desktop::Desktop`] chosen at startup, and shortcuts through a
//! [`desktop::ShortcutBackend`].
//!
//! A review reads the selection through AT-SPI, or with a guarded copy on a shortcut press
//! (`capture`), and writes a correction back only by pasting it into a field AT-SPI confirmed
//! (`replace`). The panel takes keyboard focus for a review started with the shortcut, and gives it
//! back to the app when it closes. With automatic suggestions on, AT-SPI's reports of selections
//! start a review without the shortcut (`watch`); that panel leaves focus with the app until the
//! shortcut gives it the keys.

mod apps;
mod atspi;
mod capture;
mod clipboard;
pub mod desktop;
mod log;
mod replace;
pub mod setup;
#[cfg(test)]
mod testing;
mod watch;
pub mod watchdog;

pub use super::diagnostic_log::{log_path, set_trace, trace};
pub(in crate::platform) use log::log_dir;
pub use setup::reload_autostart;

use super::{PlatformError, Rect, ReplaceOutcome};
use desktop::hyprland::HyprlandDesktop;
use desktop::shortcuts::HyprlandShortcuts;
use desktop::{Action, Binding, Desktop, FallbackDesktop, SetupCheck, ShortcutBackend, WindowRef};
use serde::Serialize;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Where a capture's text came from. Only an AT-SPI capture can be editable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Atspi,
    Copy,
    /// Settings' "Try it now" box.
    Playground,
}

#[derive(Debug, Clone)]
pub struct Capture {
    pub pid: i32,
    /// The Wayland app ID (Hyprland's window class), for example "foot" or "chromium".
    pub bundle_id: String,
    pub app_name: String,
    pub text: String,
    pub bounds: Option<Rect>,
    pub editable: bool,
    pub playground: bool,
    pub code: Vec<(usize, usize)>,
    pub source: Source,
    /// The window the text came from, which a replacement goes back to.
    pub window: Option<WindowRef>,
    /// The field, as read, which a replacement checks hasn't changed.
    pub field: Option<atspi::Field>,
}

impl Capture {
    /// Ranges of `text` a review leaves as written: code. AT-SPI reports no list markers.
    pub fn protected(&self) -> Vec<(usize, usize)> {
        supereditr_core::policy::protected_ranges(&self.code, &[])
    }

    /// Whether `other` was read from the same place as this capture, as far as the desktop and
    /// AT-SPI can tell: the same window, and the same field with the same selection offsets, read
    /// the same way. A copied selection has no field to compare.
    pub fn same_field(&self, other: &Capture) -> bool {
        let same_window = match (&self.window, &other.window) {
            (Some(a), Some(b)) => a.handle == b.handle && a.pid == b.pid,
            (None, None) => true,
            _ => false,
        };
        let same_field = match (&self.field, &other.field) {
            (Some(a), Some(b)) => {
                a.id == b.id
                    && (a.start, a.end) == (b.start, b.end)
                    && a.editable == b.editable
                    && a.embedded == b.embedded
            }
            (None, None) => true,
            _ => false,
        };
        self.source == other.source && same_window && same_field
    }

    /// How to make a copy-only capture replaceable, when SuperEditr knows: a Chromium or Electron
    /// app, VS Code among them, started without the flag hides its text from AT-SPI. Apps that stay
    /// copy-only whatever their flags (terminals, Obsidian) get no hint.
    pub fn copy_only_hint(&self) -> Option<String> {
        if self.editable || self.source != Source::Copy {
            return None;
        }
        let window = self.window.as_ref()?;
        if apps::profile(&window.app_id, &window.tags).write != apps::Write::Paste {
            return None;
        }
        if !setup::chromium_based(self.pid) || setup::started_with_flag(self.pid) {
            return None;
        }
        let flag_set = setup::flag_file(&window.app_id)
            .map(|name| setup::config_home().is_some_and(|config| setup::file_has_flag(&config, name)));
        Some(restart_hint(&self.app_name, flag_set))
    }

    /// Text read through AT-SPI: editable when the field is and the app takes pastes.
    fn read(window: WindowRef, field: atspi::Field, profile: apps::Profile, bounds: Option<Rect>) -> Self {
        Self {
            pid: window.pid,
            bundle_id: window.app_id.clone(),
            app_name: apps::display_name(&window.app_id),
            text: field.selected.clone(),
            bounds,
            editable: field.editable && profile.write == apps::Write::Paste,
            playground: false,
            code: field.code.clone(),
            source: Source::Atspi,
            window: Some(window),
            field: Some(field),
        }
    }

    /// Text from a guarded copy: never editable.
    fn copied(window: WindowRef, text: String, bounds: Option<Rect>) -> Self {
        Self {
            pid: window.pid,
            bundle_id: window.app_id.clone(),
            app_name: apps::display_name(&window.app_id),
            text,
            bounds,
            editable: false,
            playground: false,
            code: Vec::new(),
            source: Source::Copy,
            window: Some(window),
            field: None,
        }
    }
}

/// The panel's line for an app started without the flag. `flag_set` is whether the app's own flag
/// file has it, or `None` when SuperEditr doesn't know which file the app's launcher reads (an
/// Electron app can read a per-version file that Set up Omarchy leaves alone).
fn restart_hint(app: &str, flag_set: Option<bool>) -> String {
    match flag_set {
        Some(true) => format!("Restart {app} to replace text there."),
        Some(false) => format!("To replace text in {app}, run Set up Omarchy in Settings, then restart {app}."),
        None => format!("To replace text in {app}, start it with {}.", setup::FLAG),
    }
}

/// `bounds` is the box's frame inside Settings. Wayland doesn't tell a program where its window is,
/// so the desktop's answer places it on screen; without one, the panel opens at the pointer.
pub fn playground_capture(text: String, bounds: Rect) -> Capture {
    let front = desktop().front_window().ok();
    Capture {
        pid: own_pid(),
        bundle_id: String::new(),
        app_name: "SuperEditr".into(),
        text,
        bounds: in_window(front.as_ref().filter(|window| window.pid == own_pid()), bounds),
        editable: true,
        playground: true,
        code: Vec::new(),
        source: Source::Playground,
        window: None,
        field: None,
    }
}

/// Hyprland, when this session runs it.
fn hyprland() -> Option<Arc<HyprlandDesktop>> {
    static HYPRLAND: OnceLock<Option<Arc<HyprlandDesktop>>> = OnceLock::new();
    HYPRLAND.get_or_init(|| HyprlandDesktop::detect().map(Arc::new)).clone()
}

fn desktop() -> Arc<dyn Desktop> {
    match hyprland() {
        Some(hyprland) => hyprland,
        None => Arc::new(FallbackDesktop),
    }
}

static ATSPI: LazyLock<atspi::Atspi> = LazyLock::new(atspi::Atspi::default);
static SHORTCUTS: OnceLock<Arc<HyprlandShortcuts>> = OnceLock::new();
/// The window that was in front when the latest review began, which the panel gives focus back to.
static TARGET: Mutex<Option<WindowRef>> = Mutex::new(None);
/// Held while a capture or replacement runs: each one is a clipboard transaction, and two at once
/// would each take the other's copy for their own.
static CHAIN: Mutex<()> = Mutex::new(());
/// The process whose window is in front, as the desktop last reported it; 0 before it has.
static FRONT: AtomicI32 = AtomicI32::new(0);
/// How many of SuperEditr's own changes to another app's selection or text are under way (a
/// shortcut's read, which may select or copy, and a replacement), and when the last one ended.
static ACTING: Mutex<(usize, Option<Instant>)> = Mutex::new((0, None));
/// How long after SuperEditr changes an app's selection or text the app's reports of it may still
/// arrive. The selection watcher takes none of them for the user's.
const ECHO: Duration = Duration::from_millis(400);

/// One of SuperEditr's own changes to another app, while it lasts.
struct Acting;

impl Acting {
    fn begin() -> Self {
        super::lock(&ACTING).0 += 1;
        Self
    }
}

impl Drop for Acting {
    fn drop(&mut self) {
        let mut acting = super::lock(&ACTING);
        acting.0 = acting.0.saturating_sub(1);
        acting.1 = Some(Instant::now());
    }
}

/// Whether SuperEditr is changing another app's selection or text, or did a moment ago.
fn acting() -> bool {
    let (running, ended) = *super::lock(&ACTING);
    running > 0 || ended.is_some_and(|at| at.elapsed() < ECHO)
}

/// The process whose window is in front. Asked of the desktop until it has reported one.
fn front_pid() -> Option<i32> {
    match FRONT.load(Ordering::Relaxed) {
        0 => {
            let pid = desktop().front_window().ok()?.pid;
            let _ = FRONT.compare_exchange(0, pid, Ordering::Relaxed, Ordering::Relaxed);
            Some(pid)
        }
        pid => Some(pid),
    }
}

/// Starts the selection watcher: from now on, while [`watch_selections`] has it on, AT-SPI's
/// reports from the app in front become `on_event`'s events (see `watch`).
pub fn start_selection_watcher(on_event: impl Fn(super::WatchEvent) + Send + Sync + 'static) {
    let (sender, messages) = tokio::sync::mpsc::unbounded_channel();
    ATSPI.send_reports_to(sender);
    tauri::async_runtime::spawn(async move {
        watch::run(&ATSPI, messages, front_pid, acting, on_event).await;
    });
}

/// Turns the selection watcher's reports on or off: on while automatic suggestions are, so apps
/// don't report every caret move to SuperEditr when nothing would come of it.
pub fn watch_selections(on: bool) {
    if ATSPI.set_watching(on) {
        tauri::async_runtime::spawn(async { ATSPI.sync_reports().await });
    }
}

/// At launch: turns accessibility on for the session, so Qt, Firefox, Chromium and Electron apps
/// opened from now on expose their text (it's off on a fresh Omarchy, and nothing makes it stick
/// across logins), follows focus through AT-SPI, and sets up the desktop's events and shortcuts.
pub fn start(on_shortcut: impl Fn(Action) + Send + Sync + 'static) {
    tauri::async_runtime::spawn(async {
        if let Err(error) = atspi_connection::set_session_accessibility(true).await {
            eprintln!("SuperEditr: couldn’t turn on accessibility for this session: {error}");
        }
        if let Err(error) = ATSPI.follow_focus().await {
            trace(format_args!("AT-SPI focus events stopped: {error}"));
        }
    });
    tauri::async_runtime::spawn(quit_on_signal());
    match hyprland() {
        Some(hyprland) => {
            for check in hyprland.setup_status() {
                trace(format_args!("{} {}: {}", hyprland.name(), check.name, check.detail));
                if !check.ok {
                    eprintln!("SuperEditr: {}: {}", check.name, check.detail);
                }
            }
            hyprland.follow_events();
            let shortcuts = HyprlandShortcuts::new(hyprland);
            let _ = shortcuts.listen(Box::new(on_shortcut));
            let _ = SHORTCUTS.set(shortcuts.clone());
            tauri::async_runtime::spawn(shortcuts.start());
        }
        None => trace(format_args!("desktop: not Hyprland; shortcuts and the panel need Hyprland")),
    }
}

/// Quits as the tray's Quit does when the session ends or something stops SuperEditr (SIGTERM,
/// SIGINT, SIGHUP): its binds and the panel's rule stay in the compositor until taken out.
async fn quit_on_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut interrupt), Ok(mut hangup)) =
        (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup()))
    else {
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = interrupt.recv() => {}
        _ = hangup.recv() => {}
    }
    // Off the async runtime's workers: taking the binds out waits on the compositor.
    let _ = tauri::async_runtime::spawn_blocking(stop).await;
    std::process::exit(0);
}

/// Waits for the user to let go of the shortcut that started this, so keys SuperEditr sends an app
/// next (a copy, a paste) aren't combined with the shortcut's modifiers still held down: quick fix
/// pastes a few milliseconds after its shortcut, while Super, Ctrl and Alt are usually still down.
fn wait_for_shortcut_release() {
    const LIMIT: std::time::Duration = std::time::Duration::from_millis(1000);
    if let Some(shortcuts) = SHORTCUTS.get()
        && shortcuts.wait_for_release(LIMIT)
    {
        // The modifiers often come up just after the key.
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
}

/// Binds the review and quick-fix shortcuts. Returns what couldn't be bound.
pub fn set_shortcuts(bindings: &[Binding]) -> Vec<String> {
    match SHORTCUTS.get() {
        Some(shortcuts) => shortcuts.install(bindings),
        None if bindings.is_empty() => Vec::new(),
        None => vec!["SuperEditr can bind shortcuts only on Hyprland for now. Bind a key to `supereditr review` in your desktop's settings.".into()],
    }
}

/// The shortcuts left unbound because something else in the desktop uses their keys, with why.
pub fn refused_shortcuts() -> Vec<(Action, String)> {
    SHORTCUTS.get().map(|shortcuts| shortcuts.refused()).unwrap_or_default()
}

/// What in the desktop already uses this shortcut, if anything does.
pub fn shortcut_taken(accelerator: &str) -> Option<String> {
    let shortcut = desktop::Shortcut::parse(accelerator)?;
    SHORTCUTS.get()?.taken_by(&Binding { action: Action::Review, shortcut })
}

/// Takes SuperEditr's binds and window rule out of the compositor, when SuperEditr quits.
pub fn stop() {
    if let Some(shortcuts) = SHORTCUTS.get() {
        shortcuts.uninstall();
    }
}

/// Calls `on_switch` with the pid of each window that comes to the front.
pub fn start_app_switch_watcher(on_switch: impl Fn(i32) + Send + Sync + 'static) {
    std::mem::forget(desktop().watch_front_window(Box::new(move |window| {
        // Before `on_switch` closes the panel: focus stays with the window the user moved to, even
        // one of the same app, such as a second terminal on another workspace.
        FRONT.store(window.pid, Ordering::Relaxed);
        let mut target = super::lock(&TARGET);
        if moved_away_from(target.as_ref(), &window, own_pid()) {
            *target = None;
        }
        drop(target);
        on_switch(window.pid)
    })));
}

/// Whether `front`, the window now in front, is another window than `target`, the one the panel
/// would give focus back to. SuperEditr's own windows, the panel included, don't count.
fn moved_away_from(target: Option<&WindowRef>, front: &WindowRef, own: i32) -> bool {
    target.is_some_and(|target| front.pid != own && front.handle != target.handle)
}

/// Calls `on_change` each time the user moves to another workspace.
pub fn start_workspace_watcher(on_change: impl Fn() + Send + Sync + 'static) {
    std::mem::forget(desktop().watch_workspace(Box::new(on_change)));
}

/// Linux has no permission like macOS's Accessibility switch: any app in the session may use the
/// accessibility bus.
pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}

pub fn open_accessibility_settings() {}

/// System Settings is macOS's; on Linux it's always reported closed.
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

pub fn pause_double_presses(_paused: bool) {}

pub fn start_double_press_tap(
    _on_fire: impl Fn(usize) + Send + Sync + 'static,
    _on_review_key: impl Fn(crate::review_keys::Key) + Send + Sync + 'static,
) {
}

/// Wayland gives no app the keyboard of another, so the panel takes focus for its keys.
pub fn take_review_keys(_take: bool) -> bool {
    false
}

/// Gives keyboard focus back to the window the review started in, if it's still `pid`'s.
pub fn return_focus(pid: i32) {
    let target = super::lock(&TARGET).clone();
    if let Some(window) = target.filter(|window| window.pid == pid) {
        let desktop = desktop();
        tauri::async_runtime::spawn(async move {
            let _ = desktop.focus(&window).await;
        });
    }
}

/// Called once the panel has closed, before `replace`, which itself refocuses the window the text
/// came from and waits for the desktop to confirm it. This only gives the panel a moment to close.
pub fn return_to_field(_capture: &Capture) -> bool {
    std::thread::sleep(std::time::Duration::from_millis(40));
    true
}

/// A frame inside a window, in screen coordinates.
fn in_window(window: Option<&WindowRef>, frame: Rect) -> Option<Rect> {
    window?.rect.map(|at| Rect { x: at.x + frame.x, y: at.y + frame.y, ..frame })
}

pub fn own_pid() -> i32 {
    std::process::id() as i32
}

fn services<'a>(desktop: &'a dyn Desktop, clipboard: &'a clipboard::Wayland) -> capture::Services<'a> {
    capture::Services { desktop, fields: &*ATSPI, clipboard }
}

/// Reads the selection in the window in front: through AT-SPI, or, with `allow_clipboard` (a
/// shortcut press), a guarded copy. With `select_sentence` and nothing selected, first selects the
/// sentence before the caret. Runs on a worker thread.
pub fn capture(
    _target: Option<super::CaptureTarget>,
    allow_clipboard: bool,
    select_sentence: bool,
) -> Result<Capture, PlatformError> {
    let _one_at_a_time = CHAIN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // A shortcut may select the sentence before the caret, or copy. An automatic read only reads.
    let _acting = allow_clipboard.then(Acting::begin);
    let desktop = desktop();
    *super::lock(&TARGET) = desktop.front_window().ok().filter(|window| window.pid != own_pid());
    let clipboard = clipboard::Wayland;
    tauri::async_runtime::block_on(capture::capture(
        &services(desktop.as_ref(), &clipboard),
        allow_clipboard,
        select_sentence,
    ))
}

pub fn focused_app_identity() -> Option<(i32, String, String)> {
    let window = desktop().front_window().ok()?;
    let name = apps::display_name(&window.app_id);
    Some((window.pid, window.app_id, name))
}

/// Pastes `text` over the captured selection. A `proofread` of formatted text in a web editor
/// changes only the words it fixes, where the app lets SuperEditr select them; anything else
/// replaces the whole selection. Runs on a worker thread.
pub fn replace(capture: &Capture, text: &str, proofread: bool, mode: super::ReplaceMode<'_>) -> ReplaceOutcome {
    let _one_at_a_time = CHAIN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let _acting = Acting::begin();
    let desktop = desktop();
    let clipboard = clipboard::Wayland;
    tauri::async_runtime::block_on(replace::replace(
        &services(desktop.as_ref(), &clipboard),
        capture,
        text,
        proofread,
        mode,
    ))
}

/// Puts a suggestion on the clipboard, marked sensitive so clipboard history skips it.
pub fn copy_to_clipboard(text: &str) -> bool {
    clipboard::copy_text(&clipboard::Wayland, text)
        .inspect_err(|error| eprintln!("SuperEditr: couldn’t copy to the clipboard: {error}"))
        .is_ok()
}

pub fn mouse_location() -> (f64, f64) {
    desktop().cursor().unwrap_or((0.0, 0.0))
}

pub fn frontmost_pid() -> Option<i32> {
    desktop().front_window().ok().map(|window| window.pid)
}

pub fn app_identity(pid: i32) -> (String, String) {
    let window = hyprland().and_then(|h| h.windows().ok()).and_then(|all| all.into_iter().find(|w| w.pid == pid));
    match window {
        Some(window) => {
            let name = apps::display_name(&window.app_id);
            (window.app_id, name)
        }
        None => (String::new(), "this app".into()),
    }
}

/// Another app or workspace came to the front: the selection watcher forgets a selection under way.
pub fn selection_app_switched() {
    ATSPI.switched();
}

/// A mode of the program that runs instead of the app, named by its first argument:
/// `uninstall-omarchy` (`setup::uninstall_command`). Returns its exit code.
pub fn run_helper_command() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    (args.get(1).map(String::as_str) == Some("uninstall-omarchy")).then(|| setup::uninstall_command(&args[2..]))
}

/// SuperEditr's place in a Dock is macOS's; Linux has nothing to change.
pub fn set_in_dock(_app: &tauri::AppHandle, _in_dock: bool) {}

/// Whether an autostart entry pointing at this executable keeps working after a restart: it's
/// installed, not in a temporary folder (where an AppImage is mounted while it runs) or a build
/// folder. The entry's `Exec=` line holds the path unquoted, and systemd skips an entry it can't
/// parse without saying so, so a path with characters that need quoting doesn't count either.
pub fn lasting_app_path(exe: &str) -> bool {
    let plain = exe.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c));
    let temporary = ["/tmp/", "/var/tmp/", "/run/", "/dev/shm/"].iter().any(|dir| exe.starts_with(dir));
    let build = exe.contains("/target/debug/") || exe.contains("/target/release/");
    exe.starts_with('/') && plain && !temporary && !build
}

/// Whether the desktop setup is done, so Settings needn't open at launch (Linux's setup page).
pub fn desktop_set_up() -> bool {
    setup::config_home().is_some_and(|config| setup::complete(&config))
}

/// The panel's window title, which the desktop's rule for it matches.
pub const OVERLAY_TITLE: &str = desktop::lua::OVERLAY_TITLE;

/// Once at start-up. The desktop's rule for the panel matches its title: every SuperEditr window
/// shares one app ID.
pub fn init_overlay(window: &tauri::WebviewWindow) {
    let _ = window.set_title(OVERLAY_TITLE);
}

/// Where the panel goes: where it opens next, or, while it shows, where it moves.
pub fn place_overlay(at: Rect, shown: bool) {
    trace(format_args!("{}", super::log_lines::PanelPlaced { shown, at }));
    if let Err(error) = desktop().place_overlay(at, shown) {
        trace(format_args!("panel placement: {error}"));
    }
}

/// Where the desktop has the panel's window now. `None` while it isn't on screen, and on a desktop
/// that can't say where its windows are.
pub fn overlay_rect() -> Option<Rect> {
    hyprland()?.overlay_rect()
}

/// Gives the panel keyboard focus once it's on screen.
pub fn focus_overlay() {
    let desktop = desktop();
    tauri::async_runtime::spawn(async move {
        let started = std::time::Instant::now();
        match desktop.focus_overlay().await {
            Ok(()) => trace(format_args!("{}", super::log_lines::PanelFocused { took: started.elapsed() })),
            Err(error) => trace(format_args!("panel focus: {error}")),
        }
    });
}

/// Whether the panel has keyboard focus now.
pub fn overlay_focused() -> bool {
    hyprland().is_some_and(|hyprland| hyprland.overlay_focused())
}

/// The panel closed while it had focus: focus goes back to the window the review started in.
/// The user moved to another workspace. The window the text came from stays on the one they left,
/// and focusing it as the panel closes would take them back there.
pub fn forget_focus_target() {
    *super::lock(&TARGET) = None;
}

pub fn overlay_closed() {
    // Not inside an `if let` on the lock: `return_focus` takes it too.
    let target = super::lock(&TARGET).clone();
    if let Some(window) = target {
        return_focus(window.pid);
    }
}

/// The Linux setup page: what SuperEditr found, what Set up Omarchy would change, and which running
/// apps it can't read until they restart.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReport {
    /// Such as "Omarchy 4.0.6 on Hyprland 0.56.2".
    pub desktop: String,
    pub omarchy: bool,
    pub checks: Vec<SetupCheck>,
    pub changes: Vec<setup::Change>,
    pub restart: Vec<RestartApp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestartApp {
    pub name: String,
    pub reason: String,
}

/// Omarchy's version, when this is Omarchy.
fn omarchy_version() -> Option<String> {
    if !std::path::Path::new("/usr/share/omarchy").is_dir() {
        return None;
    }
    let version = std::process::Command::new("pacman")
        .args(["-Q", "omarchy"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|line| line.split_whitespace().nth(1).map(|v| v.split('-').next().unwrap_or(v).to_string()));
    Some(version.unwrap_or_default())
}

pub async fn setup_report() -> SetupReport {
    let config = setup::config_home().unwrap_or_default();
    let desktop = desktop();
    let omarchy = omarchy_version();
    let mut checks = desktop.setup_status();
    let compositor =
        checks.first().map(|check| format!("{} {}", check.name, check.detail.split(',').next().unwrap_or("")));
    let name = match (&omarchy, compositor) {
        (Some(version), Some(compositor)) => format!("Omarchy {version} on {compositor}").replace("  ", " "),
        (None, Some(compositor)) => compositor,
        (_, None) => desktop.name().to_string(),
    };

    let limit = std::time::Duration::from_secs(2);
    let enabled = tokio::time::timeout(limit, atspi_connection::read_session_accessibility()).await;
    let registered = tokio::time::timeout(limit, ATSPI.registered_pids()).await;
    checks.push(SetupCheck {
        name: "Accessibility".into(),
        ok: matches!(enabled, Ok(Ok(true))) && matches!(registered, Ok(Ok(_))),
        detail: match (&enabled, &registered) {
            (Ok(Ok(true)), Ok(Ok(_))) => "On for this session, so apps opened from now on expose their text".into(),
            (Ok(Ok(false)), _) => "Off for this session. Quit and reopen SuperEditr, which turns it on.".into(),
            (Ok(Err(error)), _) => format!("The accessibility bus didn’t answer ({error}). Is at-spi2-core installed?"),
            (_, Ok(Err(error))) => format!("The accessibility registry didn’t answer ({error})"),
            _ => "The accessibility bus didn’t answer in time".into(),
        },
    });
    checks.push(clipboard_check());
    checks.push(setup::flags_check(&config));
    checks.push(setup::autostart_check(&config));
    checks.push(keyring_check().await);
    if let Some(shortcuts) = SHORTCUTS.get() {
        checks.push(shortcuts.status());
    }
    if std::path::Path::new("/proc/driver/nvidia").exists() {
        let set = std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER").is_ok_and(|v| v == "1");
        checks.push(SetupCheck {
            name: "NVIDIA".into(),
            ok: set,
            detail: if set {
                "WEBKIT_DISABLE_DMABUF_RENDERER=1 is set".into()
            } else {
                "If SuperEditr’s windows draw blank, add WEBKIT_DISABLE_DMABUF_RENDERER=1 to a file in ~/.config/uwsm/env.d/ and log in again.".into()
            },
        });
    }

    let mut changes = setup::flag_changes(&config);
    let autostart = setup::autostart_check(&config);
    changes.push(setup::Change {
        path: setup::tilde(&config.join(setup::AUTOSTART)),
        what: if autostart.ok {
            "SuperEditr already opens at login.".into()
        } else {
            "Open SuperEditr at login.".into()
        },
        needed: !autostart.ok,
    });

    let registered = match registered {
        Ok(Ok(pids)) => Some(pids),
        _ => None,
    };
    SetupReport {
        desktop: name,
        omarchy: omarchy.is_some(),
        checks,
        changes,
        restart: needs_restart(registered.as_deref()),
    }
}

/// The running apps SuperEditr can't read until they restart: Chromium and Electron apps started
/// without the flag, and apps started before accessibility was on (not on the accessibility bus).
fn needs_restart(registered: Option<&[i32]>) -> Vec<RestartApp> {
    let Some(windows) = hyprland().and_then(|h| h.windows().ok()) else { return Vec::new() };
    let mut seen = Vec::new();
    let mut apps = Vec::new();
    for window in windows {
        if window.pid == own_pid() || seen.contains(&window.pid) {
            continue;
        }
        seen.push(window.pid);
        let profile = apps::profile(&window.app_id, &window.tags);
        if profile.terminal || profile.password_manager {
            continue;
        }
        let reason = if setup::chromium_based(window.pid) && !setup::started_with_flag(window.pid) {
            format!("started without {}", setup::FLAG)
        } else if registered.is_some_and(|pids| !pids.contains(&window.pid)) {
            "started before accessibility was on".to_string()
        } else {
            continue;
        };
        apps.push(RestartApp { name: apps::display_name(&window.app_id), reason });
    }
    apps
}

/// Whether the clipboard can be read and restored without focus (the data-control protocol).
fn clipboard_check() -> SetupCheck {
    use wl_clipboard_rs::paste::{ClipboardType, Error, Seat, get_mime_types};
    let (ok, detail) = match get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
        Err(Error::MissingProtocol { name, .. }) => {
            (false, format!("The desktop doesn’t offer {name}, so SuperEditr can’t copy or restore the clipboard"))
        }
        Err(Error::WaylandConnection(error)) => (false, format!("Couldn’t connect to the desktop: {error}")),
        _ => (true, "Read and restored through data-control".into()),
    };
    SetupCheck { name: "Clipboard".into(), ok, detail }
}

/// Whether a Secret Service keeps API keys, and whether its keyring has a password.
async fn keyring_check() -> SetupCheck {
    let owner = async {
        let connection = zbus::Connection::session().await.ok()?;
        let dbus = zbus::fdo::DBusProxy::new(&connection).await.ok()?;
        let name = zbus::names::BusName::try_from("org.freedesktop.secrets").ok()?;
        dbus.name_has_owner(name).await.ok()
    };
    let running = tokio::time::timeout(std::time::Duration::from_secs(2), owner).await.ok().flatten().unwrap_or(false);
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local/share")));
    let plain = data.map(|data| setup::plain_keyrings(&data)).unwrap_or_default();
    let detail = match (running, plain.is_empty()) {
        (false, _) => "No Secret Service is running, so API keys can’t be saved. Install gnome-keyring.".to_string(),
        (true, true) => "API keys are saved in your keyring".to_string(),
        (true, false) => format!(
            "API keys are saved in your keyring, but {} has no password (Omarchy’s default), so any program you run can read them. Seahorse (Passwords and Keys) can set one.",
            plain.join(", ")
        ),
    };
    SetupCheck { name: "Keyring".into(), ok: running, detail }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_goes_back_only_to_the_reviewed_window_itself() {
        let window = |handle: &str, pid| WindowRef {
            handle: handle.into(),
            pid,
            app_id: "foot".into(),
            title: "foot".into(),
            rect: None,
            xwayland: false,
            tags: Vec::new(),
        };
        let reviewed = window("0x1", 100);
        // A second window of the same app, on another workspace.
        assert!(moved_away_from(Some(&reviewed), &window("0x2", 100), 1));
        assert!(moved_away_from(Some(&reviewed), &window("0x3", 200), 1));
        // Back in the reviewed window, or in SuperEditr's own panel.
        assert!(!moved_away_from(Some(&reviewed), &window("0x1", 100), 1));
        assert!(!moved_away_from(Some(&reviewed), &window("0x9", 1), 1));
        assert!(!moved_away_from(None, &window("0x2", 100), 1));
    }

    #[test]
    fn supereditrs_own_changes_and_their_echo_arent_the_users() {
        // The only test that touches `ACTING`, so none runs alongside it.
        assert!(!acting());
        let first = Acting::begin();
        let second = Acting::begin();
        assert!(acting());
        drop(first);
        assert!(acting(), "the other is still under way");
        drop(second);
        assert!(acting(), "its reports may still be arriving");
        super::super::lock(&ACTING).1 = Some(Instant::now() - ECHO);
        assert!(!acting());
    }

    #[test]
    fn an_app_started_without_the_flag_is_told_how_to_be_replaceable() {
        assert_eq!(
            restart_hint("VS Code", Some(false)),
            "To replace text in VS Code, run Set up Omarchy in Settings, then restart VS Code."
        );
        assert_eq!(restart_hint("VS Code", Some(true)), "Restart VS Code to replace text there.");
        assert_eq!(
            restart_hint("Slack", None),
            "To replace text in Slack, start it with --force-renderer-accessibility."
        );
    }

    #[test]
    fn the_same_field_is_the_same_window_field_and_selection() {
        let read = || Capture {
            pid: 4242,
            bundle_id: "notes".into(),
            app_name: "Notes".into(),
            text: "Rhyan sent the KPI report.".into(),
            bounds: None,
            editable: true,
            playground: false,
            code: Vec::new(),
            source: Source::Atspi,
            window: Some(testing::window("notes")),
            field: Some(testing::field("Rhyan sent the KPI report.")),
        };
        assert!(read().same_field(&read()));
        let mut retitled = read();
        retitled.window.as_mut().unwrap().title = "Notes (edited)".into();
        assert!(read().same_field(&retitled), "a window's title isn't its identity");
        let mut other_window = read();
        other_window.window.as_mut().unwrap().handle = "0x562229d30999".into();
        assert!(!read().same_field(&other_window), "another window");
        let mut other_field = read();
        other_field.field.as_mut().unwrap().id.path = "/org/a11y/atspi/accessible/18".into();
        assert!(!read().same_field(&other_field), "another field");
        let mut moved = read();
        let field = moved.field.as_mut().unwrap();
        (field.start, field.end) = (4, 30);
        assert!(!read().same_field(&moved), "the same text elsewhere in the field");
        let mut copied = read();
        copied.source = Source::Copy;
        assert!(!read().same_field(&copied), "read by copying");
    }

    #[test]
    fn a_frame_inside_a_window_is_placed_by_the_window() {
        let frame = Rect { x: 40.0, y: 100.0, width: 500.0, height: 80.0 };
        let mut window = WindowRef {
            handle: String::new(),
            pid: 1,
            app_id: String::new(),
            title: String::new(),
            rect: None,
            xwayland: false,
            tags: Vec::new(),
        };
        assert_eq!(in_window(None, frame), None);
        assert_eq!(in_window(Some(&window), frame), None);
        window.rect = Some(Rect { x: 960.0, y: 38.0, width: 950.0, height: 1000.0 });
        assert_eq!(in_window(Some(&window), frame), Some(Rect { x: 1000.0, y: 138.0, width: 500.0, height: 80.0 }));
    }
}
