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
    assert_eq!(replay_keys(CTRL_E, &[]), [(0x11, false), (E, false), (E, true), (0x11, true)], "Ctrl already released");
    assert_eq!(
        replay_keys(CTRL_E, &[(CONTROL, 0xA3), (SHIFT, 0xA0)]),
        [(0xA0, true), (E, false), (E, true), (0xA0, false)],
        "Shift held for the next key is let go around the replay"
    );
    assert_eq!(replay_keys((CONTROL | ALT, E), &[(ALT, 0xA4)]), [(0x11, false), (E, false), (E, true), (0x11, true)]);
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
    assert_eq!(owner.calls, [Install(0, false), Wait, Install(0, false), Wait, Install(1, true), Run(1), Remove(1)]);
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
