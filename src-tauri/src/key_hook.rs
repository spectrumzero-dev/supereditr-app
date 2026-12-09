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
mod tests {
    use super::*;
    use std::time::Duration;

    const E: u16 = 0x45;
    const K: u16 = 0x4B;
    const CTRL_E: (u8, u16) = (CONTROL, E);

    fn press(vk: u16, modifiers: u8) -> Event {
        Event { vk, down: true, origin: Origin::User, modifiers, altgr: false }
    }

    fn release(vk: u16, modifiers: u8) -> Event {
        Event { down: false, ..press(vk, modifiers) }
    }

    /// What a US layout types.
    fn us(vk: u16, shift: bool, altgr: bool) -> Option<String> {
        let c = match vk {
            0x30..=0x39 if shift => *b")!@#$%^&*(".get(usize::from(vk - 0x30))?,
            0x30..=0x39 => vk as u8,
            0x41..=0x5A if altgr && vk == E => return Some("€".into()),
            0x41..=0x5A if shift => vk as u8,
            0x41..=0x5A => vk as u8 + 32,
            0xBF => {
                if shift {
                    b'?'
                } else {
                    b'/'
                }
            }
            _ => return None,
        };
        Some(char::from(c).to_string())
    }

    struct Hook {
        keyboard: Keyboard,
        detector: double_press::Shared,
        chords: Vec<(u8, u16)>,
        taking: bool,
        elsewhere: bool,
        paused: bool,
        off: bool,
        now: Instant,
    }

    impl Hook {
        fn new() -> Self {
            Hook {
                keyboard: Keyboard::default(),
                detector: double_press::Shared::default(),
                chords: vec![CTRL_E],
                taking: false,
                elsewhere: false,
                paused: false,
                off: false,
                now: Instant::now(),
            }
        }

        fn key(&mut self, event: Event) -> Outcome {
            let context = Context {
                paused: self.paused,
                off: self.off,
                taking: self.taking,
                elsewhere: self.elsewhere,
                chords: &self.chords,
            };
            self.now += Duration::from_millis(40);
            self.keyboard.decide(&event, &context, us, &self.detector, self.now)
        }

        /// Presses and releases a key, returning what was done with the press.
        fn tap(&mut self, vk: u16, modifiers: u8) -> Outcome {
            let pressed = self.key(press(vk, modifiers));
            let released = self.key(release(vk, modifiers));
            assert_eq!(released.swallow, pressed.swallow && !pressed.resend, "the release goes where the press went");
            pressed
        }
    }

    /// The key reaches the app as it was typed.
    fn passes(outcome: &Outcome) -> bool {
        !outcome.swallow && !outcome.resend && outcome.panel.is_none() && !outcome.mask
    }

    fn panel_key_of(outcome: &Outcome) -> Option<&str> {
        outcome.panel.as_ref().map(|key| key.key.as_str())
    }

    #[test]
    fn keys_pass_when_nothing_is_on() {
        let mut hook = Hook::new();
        hook.chords.clear();
        for vk in [0x41, VK_RETURN, VK_ESCAPE, 0x70] {
            assert!(passes(&hook.tap(vk, 0)), "{vk:#x}");
        }
        assert!(passes(&hook.tap(E, CONTROL)), "Ctrl+E with no double press set");
    }

    #[test]
    fn a_double_press_fires_and_neither_press_reaches_the_app() {
        let mut hook = Hook::new();
        let first = hook.tap(E, CONTROL);
        assert!(first.swallow);
        assert!(first.step.as_ref().unwrap().hold.is_some());
        let second = hook.tap(E, CONTROL);
        assert!(second.swallow);
        assert_eq!(second.step.unwrap().fire, Some(0));
    }

    #[test]
    fn holding_the_chord_down_repeats_nothing_to_the_app() {
        let mut hook = Hook::new();
        assert!(hook.key(press(E, CONTROL)).swallow);
        let repeat = hook.key(press(E, CONTROL));
        assert!(repeat.swallow);
        assert_eq!(repeat.step, None, "a repeat of a kept key isn't a second press");
        assert!(hook.key(release(E, CONTROL)).swallow);
    }

    #[test]
    fn a_key_typed_while_a_press_is_held_follows_the_replay() {
        let mut hook = Hook::new();
        hook.key(press(E, CONTROL));
        let next = hook.key(press(K, 0));
        assert_eq!(next.step.as_ref().unwrap().replay, Some(0));
        assert!(next.swallow && next.resend, "the key is sent again after the held Ctrl+E");
        assert!(!hook.key(release(K, 0)).swallow, "the app got the resent press, so it gets the release");
        assert!(hook.key(release(E, CONTROL)).swallow, "the held press's release was kept with it");
    }

    #[test]
    fn modifier_keys_never_count_as_another_key() {
        // Ctrl+E, let go of Ctrl, Ctrl+E again: pressing the chord twice also works.
        let mut hook = Hook::new();
        hook.tap(E, CONTROL);
        hook.key(release(0xA2, 0));
        assert!(passes(&hook.key(press(0xA2, CONTROL))));
        assert_eq!(hook.tap(E, CONTROL).step.unwrap().fire, Some(0));
    }

    #[test]
    fn only_the_exact_chord_is_a_double_press() {
        let mut hook = Hook::new();
        assert!(!hook.tap(E, CONTROL | SHIFT).swallow);
        assert!(!hook.tap(E, 0).swallow);
        assert!(!hook.tap(E, CONTROL | ALT).swallow);
    }

    #[test]
    fn supereditrs_own_keys_pass_and_the_probe_is_kept() {
        let mut hook = Hook::new();
        hook.taking = true;
        let ours = Event { origin: Origin::Ours, ..press(E, CONTROL) };
        assert!(passes(&hook.key(ours)), "a replayed Ctrl+E");
        assert!(passes(&hook.key(Event { origin: Origin::Ours, ..press(VK_RETURN, 0) })), "a paste's keys");
        let probe = hook.key(Event { origin: Origin::Probe, ..press(0xE8, 0) });
        assert!(probe.swallow && probe.probe);
    }

    #[test]
    fn nothing_is_taken_in_an_excluded_app_a_password_field_or_while_recording() {
        for which in ["off", "paused"] {
            let mut hook = Hook::new();
            hook.taking = true;
            match which {
                "off" => hook.off = true,
                _ => hook.paused = true,
            }
            assert!(passes(&hook.tap(E, CONTROL)), "{which}: Ctrl+E");
            assert!(passes(&hook.tap(E, CONTROL)), "{which}: twice");
            assert!(passes(&hook.tap(VK_RETURN, 0)), "{which}: Enter");
            assert!(passes(&hook.tap(0x41, 0)), "{which}: a letter");
        }
    }

    #[test]
    fn a_review_takes_the_panels_keys() {
        let mut hook = Hook::new();
        hook.taking = true;
        for (vk, modifiers, name) in [
            (VK_RETURN, 0, "Enter"),
            (VK_ESCAPE, 0, "Escape"),
            (VK_TAB, SHIFT, "Tab"),
            (VK_DOWN, 0, "ArrowDown"),
            (VK_SPACE, 0, " "),
            (VK_BACK, 0, "Backspace"),
            (0xBF, 0, "/"),
            (0x52, 0, "r"),
            (0x41, SHIFT, "A"),
            (0x33, 0, "3"),
            (0x43, CONTROL, "c"),
            (0x32, CONTROL, "2"),
            (VK_RETURN, CONTROL, "Enter"),
        ] {
            let outcome = hook.tap(vk, modifiers);
            assert!(outcome.swallow, "{name}");
            assert_eq!(panel_key_of(&outcome), Some(name));
        }
        let ctrl_c = hook.tap(0x43, CONTROL).panel.unwrap();
        assert!(ctrl_c.ctrl_key && !ctrl_c.meta_key);
    }

    #[test]
    fn alt_enter_applies_and_masks_the_alt_release() {
        let mut hook = Hook::new();
        hook.taking = true;
        let outcome = hook.tap(VK_RETURN, ALT);
        assert_eq!(panel_key_of(&outcome), Some("Enter"));
        assert!(outcome.panel.unwrap().alt_key);
        assert!(outcome.mask, "Alt released alone would open the app's menu");
        assert!(!hook.tap(VK_RETURN, 0).mask);
    }

    #[test]
    fn windows_keeps_its_own_shortcuts_during_a_review() {
        let mut hook = Hook::new();
        hook.taking = true;
        for (vk, modifiers, what) in [
            (VK_TAB, ALT, "Alt+Tab"),
            (VK_ESCAPE, ALT, "Alt+Esc"),
            (VK_SPACE, ALT, "Alt+Space"),
            (0x73, ALT, "Alt+F4"),
            (VK_ESCAPE, CONTROL, "Ctrl+Esc"),
            (VK_ESCAPE, CONTROL | SHIFT, "Ctrl+Shift+Esc"),
            (0x44, COMMAND, "Win+D"),
            (VK_RETURN, COMMAND, "Win+Enter"),
            (0x31, COMMAND, "Win+1"),
            (0x46, ALT, "Alt+F, the app's menu"),
        ] {
            assert!(passes(&hook.tap(vk, modifiers)), "{what}");
        }
    }

    #[test]
    fn other_shortcuts_reach_the_app_during_a_review() {
        let mut hook = Hook::new();
        hook.taking = true;
        for (vk, what) in [(0x56, "Ctrl+V"), (0x5A, "Ctrl+Z"), (0x38, "Ctrl+8"), (0x70, "Ctrl+F1")] {
            assert!(passes(&hook.tap(vk, CONTROL)), "{what}");
        }
        assert!(passes(&hook.tap(0x70, 0)), "F1 has no name for the panel");
        assert!(passes(&hook.tap(0x24, 0)), "Home");
    }

    #[test]
    fn altgr_types_for_the_panel() {
        let mut hook = Hook::new();
        hook.taking = true;
        let euro = hook.key(Event { altgr: true, ..press(E, CONTROL | ALT) });
        assert!(euro.swallow, "AltGr+E types € into the selection otherwise");
        let key = euro.panel.unwrap();
        assert_eq!(key.key, "€");
        assert!(!key.ctrl_key && !key.alt_key);
    }

    #[test]
    fn the_double_press_wins_over_the_panel() {
        let mut hook = Hook::new();
        hook.taking = true;
        let first = hook.tap(E, CONTROL);
        assert_eq!(first.panel, None);
        assert_eq!(hook.tap(E, CONTROL).step.unwrap().fire, Some(0), "starts a new review");
    }

    #[test]
    fn keys_pass_while_another_box_has_the_keyboard() {
        let mut hook = Hook::new();
        hook.taking = true;
        hook.elsewhere = true;
        hook.chords.clear();
        assert!(passes(&hook.tap(VK_RETURN, 0)));
        assert!(passes(&hook.tap(0x41, 0)));
    }

    #[test]
    fn a_key_held_when_the_review_opened_is_released_to_the_app() {
        let mut hook = Hook::new();
        hook.chords.clear();
        assert!(!hook.key(press(0x41, 0)).swallow);
        hook.taking = true;
        assert!(!hook.key(release(0x41, 0)).swallow, "the app saw the press");
    }

    #[test]
    fn a_kept_key_stays_kept_when_the_review_closes_before_its_release() {
        let mut hook = Hook::new();
        hook.taking = true;
        assert!(hook.key(press(VK_RETURN, 0)).swallow);
        hook.taking = false;
        assert!(hook.key(press(VK_RETURN, 0)).swallow, "a repeat");
        assert!(hook.key(release(VK_RETURN, 0)).swallow);
        assert!(passes(&hook.tap(VK_RETURN, 0)), "the next press is the app's");
    }

    #[test]
    fn a_replay_sends_exactly_the_chord() {
        assert_eq!(replay_keys(CTRL_E, &[(CONTROL, 0xA2)]), [(E, false), (E, true)], "Ctrl still held");
        assert_eq!(
            replay_keys(CTRL_E, &[]),
            [(0x11, false), (E, false), (E, true), (0x11, true)],
            "Ctrl already released"
        );
        assert_eq!(
            replay_keys(CTRL_E, &[(CONTROL, 0xA3), (SHIFT, 0xA0)]),
            [(0xA0, true), (E, false), (E, true), (0xA0, false)],
            "Shift held for the next key is let go around the replay"
        );
        assert_eq!(
            replay_keys((CONTROL | ALT, E), &[(ALT, 0xA4)]),
            [(0x11, false), (E, false), (E, true), (0x11, true)]
        );
    }

    #[test]
    fn ctrl_with_c_x_or_insert_is_a_copy_key() {
        for vk in [0x43, 0x58, 0x2D] {
            assert!(is_copy_key(&press(vk, CONTROL)), "{vk:#x}");
            assert!(is_copy_key(&press(vk, CONTROL | SHIFT)), "{vk:#x} with Shift");
            assert!(!is_copy_key(&release(vk, CONTROL)), "{vk:#x} let go");
            assert!(!is_copy_key(&press(vk, 0)), "{vk:#x} alone");
        }
        assert!(!is_copy_key(&press(0x56, CONTROL)), "Ctrl+V");
        assert!(!is_copy_key(&Event { altgr: true, ..press(0x43, CONTROL | ALT) }), "AltGr+C types a character");
    }

    #[test]
    fn a_copy_key_counts_as_the_users_when_it_reaches_the_app() {
        let mut hook = Hook::new();
        let copy = press(0x43, CONTROL);
        assert!(is_user_copy(&copy, &hook.key(copy)), "passed on");
        hook.key(release(0x43, CONTROL));
        hook.key(press(E, CONTROL));
        let after_held = hook.key(copy);
        assert!(after_held.resend, "kept, and sent again after the held Ctrl+E");
        assert!(is_user_copy(&copy, &after_held), "the app still gets it");
        hook.key(release(0x43, CONTROL));
        hook.key(release(E, CONTROL));
        hook.taking = true;
        let taken = hook.key(copy);
        assert!(taken.panel.is_some());
        assert!(!is_user_copy(&copy, &taken), "the panel took it");
        let ours = Event { origin: Origin::Ours, ..copy };
        assert!(!is_user_copy(&ours, &Outcome::pass()), "SuperEditr's own");
    }

    #[test]
    fn selecting_keys_select_and_typing_keys_move_on() {
        let pass = Outcome::pass();
        let of = |event: Event| selection_key(&event, &pass, false);
        for vk in [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, 0x21, 0x22, 0x23, 0x24] {
            assert_eq!(of(press(vk, SHIFT)), Some(SelectionKey::Selects), "Shift with {vk:#x}");
            assert_eq!(of(press(vk, SHIFT | CONTROL)), Some(SelectionKey::Selects), "Ctrl+Shift with {vk:#x}");
            assert_eq!(of(press(vk, 0)), Some(SelectionKey::Types), "{vk:#x} moves the caret");
            assert_eq!(of(press(vk, CONTROL)), Some(SelectionKey::Types), "Ctrl with {vk:#x} too");
        }
        assert_eq!(of(press(0x41, CONTROL)), Some(SelectionKey::Selects), "Ctrl+A");
        for (vk, modifiers) in
            [(E, 0), (E, SHIFT), (VK_RETURN, 0), (VK_SPACE, 0), (VK_BACK, CONTROL), (0x56, CONTROL), (0x5A, CONTROL)]
        {
            assert_eq!(of(press(vk, modifiers)), Some(SelectionKey::Types), "{vk:#x} with {modifiers:#x}");
        }
        assert_eq!(of(Event { altgr: true, ..press(E, CONTROL | ALT) }), Some(SelectionKey::Types), "AltGr types");
    }

    #[test]
    fn keys_that_leave_the_selection_alone_say_nothing() {
        let pass = Outcome::pass();
        let of = |event: Event| selection_key(&event, &pass, false);
        assert_eq!(of(press(0x43, CONTROL)), None, "Ctrl+C copies the selection");
        assert_eq!(of(press(VK_RETURN, ALT)), None, "Alt+Enter applies a suggestion");
        assert_eq!(of(press(0x46, ALT)), None, "Alt+F opens a menu");
        assert_eq!(of(press(E, COMMAND)), None, "the Windows key's shortcuts");
        assert_eq!(of(press(0x71, CONTROL | SHIFT)), None, "a function key");
        assert_eq!(of(press(0xA0, SHIFT)), None, "Shift alone");
        assert_eq!(of(release(E, 0)), None, "a release");
        assert_eq!(of(Event { origin: Origin::Ours, ..press(E, 0) }), None, "SuperEditr's own");
        assert_eq!(selection_key(&press(E, 0), &pass, true), None, "an excluded app or a password field");
        assert_eq!(selection_key(&press(E, 0), &Outcome::swallow(), false), None, "kept from the app");
        let resent = Outcome { swallow: true, resend: true, ..Outcome::default() };
        assert_eq!(selection_key(&press(E, 0), &resent, false), Some(SelectionKey::Types), "sent on after a replay");
    }

    #[test]
    fn a_probe_is_due_only_after_input_the_hook_missed() {
        let every = PROBE_EVERY_MS;
        assert!(should_probe(100_000, 99_000, 90_000, 80_000), "input since the hook last saw a key");
        assert!(!should_probe(100_000, 90_000, 90_000, 80_000), "the hook saw the last input");
        assert!(!should_probe(100_000, 89_000, 90_000, 80_000), "nothing since");
        assert!(!should_probe(100_000, 99_000, 90_000, 100_000 - every + 1), "checked moments ago");
        assert!(should_probe(100_000, 99_000, 90_000, 100_000 - every));
        // The tick count wrapped between the last key and now.
        assert!(should_probe(500, 400, u32::MAX - 100, u32::MAX - every));
    }

    #[test]
    fn a_probe_is_due_after_install_however_long_windows_has_been_up() {
        // Up for no time, for a day, past 24.8 days (the tick's top bit set), and about to wrap.
        for installed in [0, 86_400_000, 0x8000_0000 + 10_000, u32::MAX - 1_000] {
            let (seen, probed) = probe_clock_at_install(installed);
            assert!(!should_probe(installed, installed.wrapping_sub(50), seen, probed), "{installed}: input before");
            assert!(!should_probe(installed, installed, seen, probed), "{installed}: no input since");
            let later = installed.wrapping_add(3_000);
            let typed = installed.wrapping_add(2_000);
            assert!(should_probe(later, typed, seen, probed), "{installed}: input the hook never saw");
        }
    }

    #[test]
    fn the_double_press_is_never_matched_by_altgr() {
        // Ctrl+Alt+E pressed twice, saved on a Mac: AltGr+E types € on many layouts.
        let mut hook = Hook::new();
        hook.chords = vec![(CONTROL | ALT, E)];
        let euro = Event { altgr: true, ..press(E, CONTROL | ALT) };
        for _ in 0..2 {
            assert!(passes(&hook.key(euro)), "€ reaches the app");
            assert!(passes(&hook.key(Event { down: false, ..euro })));
        }
        assert!(hook.tap(E, CONTROL | ALT).swallow, "left Ctrl and Alt still press the chord");
    }

    #[test]
    fn supereditrs_own_windows_are_never_excluded() {
        let never_read = || true;
        assert!(excluded_in_front(40, 7, never_read));
        assert!(!excluded_in_front(7, 7, never_read), "Settings in front of an excluded app");
        assert!(!excluded_in_front(0, 7, never_read), "nothing in front");
        assert!(!excluded_in_front(40, 7, || false));
    }

    #[test]
    fn only_the_window_in_front_says_whether_a_password_field_has_the_keyboard() {
        assert!(password_after_focus(true, false, false), "a background tab's focus keeps the password field's");
        assert!(!password_after_focus(false, true, false), "nor does a background password field count");
        assert!(password_after_focus(false, true, true));
        assert!(!password_after_focus(true, false, true), "the user moved on in the same window");
    }

    /// What the hook's thread did, in order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        /// Tried to install hook number n, counting from 1, and got this.
        Install(usize, bool),
        Wait,
        Run(usize),
        Checked(usize, Probe),
        Missed(usize),
        Remove(usize),
    }
    use Call::*;

    /// A pretend system: Windows accepts or refuses each install from a list, the message loop
    /// wakes from a list (`Quit` once it runs out), a probe is due from a list, and each probe
    /// finds what the next answer says.
    #[derive(Default)]
    struct Pretend {
        installs: std::collections::VecDeque<bool>,
        wakes: std::collections::VecDeque<Wake>,
        due: std::collections::VecDeque<bool>,
        probes: std::collections::VecDeque<Probe>,
        hooks: usize,
        calls: Vec<Call>,
    }

    impl HookOwner for Pretend {
        fn install(&mut self) -> bool {
            let ok = self.installs.pop_front().unwrap_or(true);
            if ok {
                self.hooks += 1;
            }
            self.calls.push(Install(self.hooks, ok));
            ok
        }
        fn wait(&mut self) {
            self.calls.push(Wait);
        }
        fn run(&mut self) -> Wake {
            self.calls.push(Run(self.hooks));
            self.wakes.pop_front().unwrap_or(Wake::Quit)
        }
        fn probe_due(&mut self) -> bool {
            self.due.pop_front().unwrap_or(false)
        }
        fn probe(&mut self) -> Probe {
            let found = self.probes.pop_front().unwrap_or(Probe::Seen);
            self.calls.push(Checked(self.hooks, found));
            found
        }
        fn missed(&mut self) {
            self.calls.push(Missed(self.hooks));
        }
        fn remove(&mut self) {
            self.calls.push(Remove(self.hooks));
        }
    }

    /// Runs the thread until it is asked to end, at most `passes` times.
    fn run(owner: &mut Pretend, passes: usize) {
        for _ in 0..passes {
            if !own_hook(owner) {
                return;
            }
        }
    }

    #[test]
    fn a_hook_windows_removed_is_installed_again() {
        let mut owner = Pretend {
            wakes: [Wake::TimedOut, Wake::TimedOut, Wake::TimedOut].into(),
            due: [false, true, true].into(),
            probes: [Probe::Seen, Probe::Missed].into(),
            ..Pretend::default()
        };
        run(&mut owner, 3);
        assert_eq!(
            owner.calls,
            [
                Install(1, true),
                Run(1),
                Run(1),
                Checked(1, Probe::Seen),
                Run(1),
                Checked(1, Probe::Missed),
                Missed(1),
                Remove(1),
                Install(2, true),
                Run(2),
                Remove(2),
            ]
        );
    }

    #[test]
    fn an_unsure_probe_keeps_the_hook() {
        let mut owner = Pretend {
            wakes: [Wake::TimedOut].into(),
            due: [true].into(),
            probes: [Probe::Unsure].into(),
            ..Pretend::default()
        };
        run(&mut owner, 3);
        assert_eq!(owner.calls, [Install(1, true), Run(1), Checked(1, Probe::Unsure), Run(1), Remove(1)]);
    }

    #[test]
    fn a_refused_install_waits_and_tries_again() {
        let mut owner = Pretend { installs: [false, false].into(), ..Pretend::default() };
        run(&mut owner, 3);
        assert_eq!(
            owner.calls,
            [Install(0, false), Wait, Install(0, false), Wait, Install(1, true), Run(1), Remove(1)]
        );
    }

    #[test]
    fn no_probe_runs_unless_one_is_due() {
        let mut owner = Pretend {
            wakes: [Wake::TimedOut, Wake::TimedOut].into(),
            probes: [Probe::Missed].into(),
            ..Default::default()
        };
        run(&mut owner, 2);
        assert_eq!(owner.calls, [Install(1, true), Run(1), Run(1), Run(1), Remove(1)]);
    }
}
