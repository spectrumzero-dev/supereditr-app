//! What a low-level keyboard hook does with each key: the decisions of Windows' `WH_KEYBOARD_LL`
//! hook (`platform::windows::keyboard`), over plain data, so every platform's tests run them.
//!
//! The hook sees every key typed anywhere before any window does, and before Windows matches a key
//! to a `RegisterHotKey` shortcut. For each key it decides one of:
//!
//! - **Pass it on**, the answer for almost every key: SuperEditr's own keys (tagged), modifier
//!   keys, every key while Settings records a shortcut, and every key while an excluded app or a
//!   password field is in front.
//! - **Give it to the panel**: while a review the user opened shows, the panel's keys
//!   (`review_keys::Key::for_panel`) go to the panel and never reach the app, so the app keeps the
//!   foreground and the panel never needs the keyboard.
//! - **Hold it for a double press**: the first press of a double-press shortcut waits for the
//!   second (`double_press::Detector`).
//!
//! A key whose press was kept from the app has its release kept too, so no app sees a release
//! without its press.
//!
//! The owner loop at the end ([`own_hook`]) installs the hook, notices when Windows removed it, and
//! installs it again.

use crate::double_press::{self, ALT, COMMAND, CONTROL, SHIFT, Step};
use crate::platform::selection_reports::Key as SelectionKey;
use crate::review_keys::Key;
use std::time::Instant;

/// Who sent a key, from the tag in its extra information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The keyboard, or another program.
    User,
    /// SuperEditr: a replayed chord, a paste, or a key that does nothing.
    Ours,
    /// SuperEditr's check that the hook is still installed: the hook swallows it.
    Probe,
}

/// One key event as the hook sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    /// The Windows virtual key.
    pub vk: u16,
    /// A press (or a repeat while held) rather than a release.
    pub down: bool,
    pub origin: Origin,
    /// The modifiers held, as `double_press` bits; COMMAND is the Windows key.
    pub modifiers: u8,
    /// Right Alt is held with Ctrl: AltGr, which types characters (€, @) on many layouts. Windows
    /// reports it as Ctrl and Alt.
    pub altgr: bool,
}

/// What the hook knows when a key arrives.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// Settings is recording a shortcut, and needs every key.
    pub paused: bool,
    /// An excluded app or a password field is in front: SuperEditr takes nothing.
    pub off: bool,
    /// A review the user opened shows, and the panel takes its keys.
    pub taking: bool,
    /// Something other than the app under review has the keyboard
    /// (`review_keys::keyboard_is_elsewhere`).
    pub elsewhere: bool,
    /// The double-press shortcuts, as modifiers and a virtual key, in the detector's order.
    pub chords: &'a [(u8, u16)],
}

/// What to do with one key event.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Keep the key from every app.
    pub swallow: bool,
    /// Alt is held and its key was kept from the app: send a key that does nothing, or the app
    /// would see Alt pressed and released alone and open its menu.
    pub mask: bool,
    /// Give this key to the panel.
    pub panel: Option<Key>,
    /// The double-press detector's step: a held chord to replay, a press to hold, an action to run.
    pub step: Option<Step>,
    /// A held chord is replayed before this key, which must reach the app after it: the hook keeps
    /// this key and sends a copy once the replay is sent.
    pub resend: bool,
    /// The key is SuperEditr's probe: the hook is still installed.
    pub probe: bool,
}

impl Outcome {
    fn pass() -> Self {
        Outcome::default()
    }

    fn swallow() -> Self {
        Outcome { swallow: true, ..Outcome::default() }
    }
}

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_DELETE: u16 = 0x2E;

/// Shift, Ctrl, Alt and the Windows keys, each side and either.
pub fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// The name a web page's `KeyboardEvent.key` gives a key that types nothing.
fn named(vk: u16) -> Option<&'static str> {
    Some(match vk {
        VK_RETURN => "Enter",
        VK_TAB => "Tab",
        VK_SPACE => " ",
        VK_BACK => "Backspace",
        VK_ESCAPE => "Escape",
        VK_DELETE => "Delete",
        VK_LEFT => "ArrowLeft",
        VK_RIGHT => "ArrowRight",
        VK_DOWN => "ArrowDown",
        VK_UP => "ArrowUp",
        _ => return None,
    })
}

/// Names a key press for the panel, as the page would see it typed, or `None` for a key Windows
/// keeps for itself or one with no name (F-keys, Home). `typed` gives what a key types in the
/// current layout with Shift and AltGr as given, or `None` for nothing.
///
/// Windows keeps the Windows key's shortcuts, Alt with a key (Alt+Tab, Alt+Esc, Alt+Space) and
/// Ctrl+Esc for itself, so these always reach Windows; Alt+Enter, which applies, is the exception.
/// With Ctrl or Alt held, a key is named by what it types alone (Ctrl+C is "c"), as the page sees
/// it. AltGr is not Ctrl and Alt but a way to type.
pub fn panel_key(event: &Event, typed: impl FnOnce(u16, bool, bool) -> Option<String>) -> Option<Key> {
    if event.modifiers & COMMAND != 0 {
        return None;
    }
    let (ctrl, alt) =
        if event.altgr { (false, false) } else { (event.modifiers & CONTROL != 0, event.modifiers & ALT != 0) };
    let shift = event.modifiers & SHIFT != 0;
    if alt && event.vk != VK_RETURN || ctrl && event.vk == VK_ESCAPE {
        return None;
    }
    let key = match named(event.vk) {
        Some(name) => name.to_string(),
        None if ctrl => typed(event.vk, false, false)?.to_lowercase(),
        None => typed(event.vk, shift, event.altgr)?,
    };
    if key.is_empty() || key.chars().any(char::is_control) {
        return None;
    }
    Some(Key { key, meta_key: false, ctrl_key: ctrl, alt_key: alt, shift_key: shift })
}

/// Which keys are down, as far as the hook has seen, and which of them it kept from the apps.
pub struct Keyboard {
    down: [bool; 256],
    swallowed: [bool; 256],
}

impl Default for Keyboard {
    fn default() -> Self {
        Keyboard { down: [false; 256], swallowed: [false; 256] }
    }
}

impl Keyboard {
    /// Decides what to do with `event`. `typed` names a character key for the panel (see
    /// [`panel_key`]), and `detector` holds the first press of a double press.
    pub fn decide(
        &mut self,
        event: &Event,
        context: &Context<'_>,
        typed: impl FnOnce(u16, bool, bool) -> Option<String>,
        detector: &double_press::Shared,
        now: Instant,
    ) -> Outcome {
        let index = usize::from(event.vk & 0xFF);
        match event.origin {
            Origin::Probe => return Outcome { probe: true, ..Outcome::swallow() },
            Origin::Ours => return Outcome::pass(),
            Origin::User => {}
        }
        if !event.down {
            self.down[index] = false;
            let kept = std::mem::take(&mut self.swallowed[index]);
            return if kept { Outcome::swallow() } else { Outcome::pass() };
        }
        // Windows repeats a held key's press; the first press after a release isn't a repeat.
        let repeat = std::mem::replace(&mut self.down[index], true);
        if self.swallowed[index] {
            // A key held down after its press was kept: its repeats are kept too.
            return Outcome::swallow();
        }
        if is_modifier(event.vk) || context.paused || context.off {
            return Outcome::pass();
        }
        // AltGr types a character, though Windows reports it as Ctrl and Alt: never a shortcut.
        let matched = (!event.altgr)
            .then(|| context.chords.iter().position(|&(modifiers, vk)| vk == event.vk && modifiers == event.modifiers))
            .flatten();
        // A double-press shortcut still works during a review: pressed twice, it starts a new one.
        if matched.is_none()
            && context.taking
            && !context.elsewhere
            && let Some(key) = panel_key(event, typed).filter(Key::for_panel)
        {
            self.swallowed[index] = true;
            return Outcome { mask: event.modifiers & ALT != 0, panel: Some(key), ..Outcome::swallow() };
        }
        if context.chords.is_empty() {
            return Outcome::pass();
        }
        let step = detector.press(matched, repeat, now);
        let resend = step.pass && step.replay.is_some();
        let swallow = !step.pass || resend;
        // A resent key reaches the app, so its release must too.
        self.swallowed[index] = swallow && !resend;
        Outcome {
            swallow,
            mask: swallow && !resend && event.modifiers & ALT != 0,
            resend,
            step: Some(step),
            ..Outcome::default()
        }
    }
}

/// The key presses and releases that replay a held chord, as (virtual key, release) pairs: the
/// chord's modifiers that aren't held are pressed around the key, and those held that aren't the
/// chord's are released around it and pressed again, so the app sees exactly the chord. `held` is
/// each modifier bit with the virtual key that holds it.
pub fn replay_keys(chord: (u8, u16), held: &[(u8, u16)]) -> Vec<(u16, bool)> {
    const MODIFIER_KEYS: [(u8, u16); 4] = [(CONTROL, 0x11), (ALT, 0x12), (SHIFT, 0x10), (COMMAND, 0x5B)];
    let (modifiers, vk) = chord;
    let held_bits = held.iter().fold(0, |bits, &(bit, _)| bits | bit);
    let extra: Vec<u16> = held.iter().filter(|&&(bit, _)| modifiers & bit == 0).map(|&(_, key)| key).collect();
    let missing: Vec<u16> = MODIFIER_KEYS
        .iter()
        .filter(|&&(bit, _)| modifiers & bit != 0 && held_bits & bit == 0)
        .map(|&(_, k)| k)
        .collect();
    let mut keys = Vec::new();
    keys.extend(extra.iter().map(|&key| (key, true)));
    keys.extend(missing.iter().map(|&key| (key, false)));
    keys.extend([(vk, false), (vk, true)]);
    keys.extend(missing.iter().rev().map(|&key| (key, true)));
    keys.extend(extra.iter().rev().map(|&key| (key, false)));
    keys
}

/// Whether `event` presses a copy key: Ctrl with C, X or Insert. AltGr is a way to type, not Ctrl.
/// A guarded copy asks whether the user pressed one themselves (`platform::windows::input`), and
/// only the hook can tell theirs from SuperEditr's own, by the tag on SuperEditr's keys.
pub fn is_copy_key(event: &Event) -> bool {
    event.down && event.modifiers & CONTROL != 0 && !event.altgr && matches!(event.vk, 0x43 | 0x58 | 0x2D)
}

/// Whether `event` is a copy key the user pressed into an app, given what the hook did with it: one
/// it passed on, or one it kept only to send again after a replayed press, which reaches the app
/// all the same, though tagged as SuperEditr's. One the panel took never reached an app.
pub fn is_user_copy(event: &Event, outcome: &Outcome) -> bool {
    event.origin == Origin::User && is_copy_key(event) && (!outcome.swallow || outcome.resend)
}

/// What a key the user pressed into an app says about its selection, for Windows's selection
/// watcher (`selection_reports`), given what the hook did with it: Shift with an arrow, Home/End or
/// Page Up/Down, or Ctrl+A makes a selection; a key that types, deletes, pastes, undoes or moves the
/// caret means the user has moved on. Nothing for a key that never reached the app, a key while
/// SuperEditr takes nothing (`off`), a modifier alone, a release, a function key, and any other
/// shortcut (Ctrl+C copies the selection, Alt opens a menu): those leave the selection as it is.
pub fn selection_key(event: &Event, outcome: &Outcome, off: bool) -> Option<SelectionKey> {
    let reached_app = !outcome.swallow || outcome.resend;
    if event.origin != Origin::User || !event.down || off || !reached_app || is_modifier(event.vk) {
        return None;
    }
    if event.modifiers & COMMAND != 0 || matches!(event.vk, 0x70..=0x87) {
        return None;
    }
    let (ctrl, alt) =
        if event.altgr { (false, false) } else { (event.modifiers & CONTROL != 0, event.modifiers & ALT != 0) };
    let navigation = matches!(event.vk, 0x21..=0x28);
    if alt {
        return None;
    }
    if navigation && event.modifiers & SHIFT != 0 || ctrl && event.vk == 0x41 {
        return Some(SelectionKey::Selects);
    }
    if ctrl && !(navigation || matches!(event.vk, VK_BACK | VK_DELETE | 0x56 | 0x58 | 0x59 | 0x5A)) {
        return None;
    }
    Some(SelectionKey::Types)
}

/// How often, at most, the hook is checked while the user is active.
pub const PROBE_EVERY_MS: u32 = 5_000;

/// Whether to check that the hook is still installed: the user typed or moved the mouse since the
/// hook last saw a key, and the last check was long enough ago. Each is a tick count in milliseconds
/// (`GetTickCount`, which wraps every 49.7 days). With no input since the hook last saw a key there
/// is nothing to check, and the check itself, a key, would keep the screen from sleeping.
pub fn should_probe(now: u32, last_input: u32, last_seen: u32, last_probed: u32) -> bool {
    let input_since_seen = (last_input.wrapping_sub(last_seen) as i32) > 0;
    input_since_seen && now.wrapping_sub(last_probed) >= PROBE_EVERY_MS
}

/// What the hook's thread starts its probe clock from, at `now` when the hook is installed: the
/// hook has seen everything up to now (input before it was installed isn't its to see), and no
/// probe has been sent, so one may go as soon as there is input the hook missed. Both are near
/// `now`, so `should_probe` compares ticks a short way apart however long Windows has been up.
pub fn probe_clock_at_install(now: u32) -> (u32, u32) {
    (now, now.wrapping_sub(PROBE_EVERY_MS))
}

/// Whether the app in front is one SuperEditr never reads, so the hook takes none of its keys.
/// `pid` is the app's process, 0 for none; SuperEditr's own windows (Settings, the panel) are never
/// excluded, whatever was in front before them.
pub fn excluded_in_front(pid: i32, own_pid: i32, never_read: impl FnOnce() -> bool) -> bool {
    pid != 0 && pid != own_pid && never_read()
}

/// Whether a password field has the keyboard after a focus event: `protected` says the focused
/// control is one, and `in_front` that it is in the window in front. Every app on the desktop sends
/// focus events, background tabs and notifications too, and those say nothing about where the user
/// types, so they leave it as it `was`. A new window in front clears it first (`was` false).
pub fn password_after_focus(was: bool, protected: bool, in_front: bool) -> bool {
    if in_front { protected } else { was }
}

/// Why the hook's message loop returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// A while passed: time to see whether the hook is still there.
    TimedOut,
    /// The thread was asked to end.
    Quit,
}

/// What a check that the hook is installed found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// The hook saw the probe key.
    Seen,
    /// The probe key was sent and the hook never saw it: Windows removed the hook.
    Missed,
    /// No answer to be had: the key couldn't be sent, or a window SuperEditr can't hook (one run as
    /// administrator, the sign-in screen) has the keyboard.
    Unsure,
}

/// What the hook's thread does to the system, so the order of its steps can be tested against a
/// pretend one (`tests`). `platform::windows::keyboard` has the real one.
pub trait HookOwner {
    /// Installs the hook on this thread. False when Windows refused it.
    fn install(&mut self) -> bool;
    /// Waits, with no hook installed, before trying again.
    fn wait(&mut self);
    /// Runs this thread's message loop for a while; the hook's callback runs inside it.
    fn run(&mut self) -> Wake;
    /// Whether a check is due ([`should_probe`]).
    fn probe_due(&mut self) -> bool;
    /// Sends the probe key and runs the message loop until the hook sees it, or for a short while.
    fn probe(&mut self) -> Probe;
    /// Notes that Windows removed the hook, before it is installed again.
    fn missed(&mut self);
    /// Removes the hook.
    fn remove(&mut self);
}

/// One pass of the hook's thread: installs the hook and keeps it until a probe finds that Windows
/// removed it, or the thread is asked to end. Returns false once asked to end. The thread runs this
/// until then, so a removed hook is installed again.
pub fn own_hook(owner: &mut impl HookOwner) -> bool {
    if !owner.install() {
        owner.wait();
        return true;
    }
    let mut going = true;
    loop {
        if owner.run() == Wake::Quit {
            going = false;
            break;
        }
        if owner.probe_due() && owner.probe() == Probe::Missed {
            owner.missed();
            break;
        }
    }
    owner.remove();
    going
}

#[cfg(test)]
mod tests;
