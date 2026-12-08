//! Keys SuperEditr sends: Ctrl+C for a guarded copy, Ctrl+V for a paste, a replayed double-press
//! chord, and the keyboard hook's probe.
//!
//! Every event carries `TAG` in `dwExtraInfo` (the probe, `PROBE_TAG`), so the keyboard hook
//! (`keyboard`) can tell SuperEditr's own input from the user's. The user's Ctrl and Shift are usually still down when the shortcut's
//! `WM_HOTKEY` arrives, and Ctrl+V sent then would be Ctrl+Shift+V, so held modifiers are released
//! first. Releasing a held Windows key on its own would open Start, so a key that does nothing is
//! sent in between, as PowerToys does.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
};

use super::capture::InputWatch;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// "SESE", marking events SuperEditr sent.
pub const TAG: usize = 0x5345_5345;
/// A virtual key no layout assigns (0xE8 is unassigned), sent so a released Windows key doesn't
/// open Start, and so Windows counts SuperEditr as the last to send input.
const NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
/// "SEPR", marking the keyboard hook's probe, which the hook keeps from every app.
pub const PROBE_TAG: usize = 0x5345_5052;

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    tagged(vk, up, TAG)
}

fn tagged(vk: VIRTUAL_KEY, up: bool, tag: usize) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if matches!(vk, VK_RCONTROL | VK_RMENU | VK_RWIN | VK_LWIN | VK_INSERT) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: tag } },
    }
}

fn send(inputs: &[INPUT]) -> bool {
    // SAFETY: the slice passes its own length, and `cbsize` is the size of the `INPUT`s in it.
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    LAST_SENT.store(since_start(), Ordering::SeqCst);
    sent as usize == inputs.len()
}

/// Milliseconds since SuperEditr first asked.
fn since_start() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// When SuperEditr last sent keys (`since_start`).
static LAST_SENT: AtomicU64 = AtomicU64::new(0);
/// For this long after SuperEditr's own keys, a key that's down is taken for one of them.
const OWN_KEYS_MS: u64 = 150;
const KEY_POLL: Duration = Duration::from_millis(10);
/// The longest a key watch runs, whatever its owner does.
const KEY_WATCH_LIMIT: Duration = Duration::from_secs(30);

/// Whether a copy key is down now: Ctrl with C, X or Insert.
fn copy_keys_down() -> bool {
    held(VK_CONTROL) && [VIRTUAL_KEY(u16::from(b'C')), VIRTUAL_KEY(u16::from(b'X')), VK_INSERT].into_iter().any(held)
}

/// How recently the keyboard hook must have seen a copy key for one down now to be the one it saw.
const HOOK_SAW_WITHIN: Duration = Duration::from_secs(1);

/// Starts watching for the user pressing a copy key themselves (Ctrl+C, Ctrl+X or Ctrl+Insert). The
/// function returned says whether they did, and says yes when the watch couldn't start. Dropping it
/// ends the watch.
///
/// While the keyboard hook is installed, it counts the user's copy keys, telling them from
/// SuperEditr's own by their tag (`keyboard::user_copies`); a count that changed during the watch
/// says so, even if the hook was installed or removed meanwhile. The key state, which a thread of the
/// watch's own polls, can't: a key down just after SuperEditr sent its own is taken for one of them.
/// That guess fails when Windows is slow to deliver SuperEditr's keys, as it can be while the app in
/// front isn't responding, so a copy key down that the hook saw is left to the hook's count. One it
/// didn't see means Windows removed the hook, and counts as the user's.
pub fn watch_copy_keys() -> InputWatch {
    let copies = super::keyboard::user_copies();
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let pressed = Arc::new(AtomicBool::new(false));
    let stop = Stop(Arc::new(AtomicBool::new(false)));
    let (seen, stopped) = (pressed.clone(), stop.0.clone());
    let watching = std::thread::Builder::new().name("copy keys".into()).spawn(move || {
        let started = Instant::now();
        while !stopped.load(Ordering::SeqCst) && started.elapsed() < KEY_WATCH_LIMIT {
            // Without the hook, a user's own Ctrl+C within OWN_KEYS_MS of SuperEditr's keys is taken
            // for SuperEditr's.
            let ours = since_start().saturating_sub(LAST_SENT.load(Ordering::SeqCst)) < OWN_KEYS_MS;
            if !ours && copy_keys_down() && !super::keyboard::saw_copy_key(HOOK_SAW_WITHIN) {
                seen.store(true, Ordering::SeqCst);
                return;
            }
            std::thread::sleep(KEY_POLL);
        }
    });
    if watching.is_err() {
        pressed.store(true, Ordering::SeqCst);
    }
    Box::new(move || {
        let _ends_with_this = &stop;
        pressed.load(Ordering::SeqCst) || super::keyboard::user_copies() != copies
    })
}

pub fn held(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: takes and returns plain integers.
    (unsafe { GetAsyncKeyState(i32::from(vk.0)) }) < 0
}

const MODIFIERS: [VIRTUAL_KEY; 8] =
    [VK_LSHIFT, VK_RSHIFT, VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];

/// Sends a key-up for every modifier Windows thinks is down. Returns how many there were.
pub fn release_modifiers() -> usize {
    let down: Vec<VIRTUAL_KEY> = MODIFIERS.into_iter().filter(|&vk| held(vk)).collect();
    if down.is_empty() {
        return 0;
    }
    let mut inputs = vec![key(NOTHING, false), key(NOTHING, true)];
    inputs.extend(down.iter().map(|&vk| key(vk, true)));
    send(&inputs);
    down.len()
}

/// Waits up to `limit` for the user to let go of every modifier, then releases any still held.
pub fn wait_for_modifiers(limit: std::time::Duration) {
    let started = std::time::Instant::now();
    while MODIFIERS.into_iter().any(held) && started.elapsed() < limit {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    release_modifiers();
}

/// Ctrl and a letter (`b'C'`, `b'V'`), tagged. Returns whether Windows took every event; it says
/// nothing about whether the app got them (a higher-integrity window drops them silently).
pub fn ctrl(letter: u8) -> bool {
    let letter = VIRTUAL_KEY(u16::from(letter));
    send(&[key(VK_CONTROL, false), key(letter, false), key(letter, true), key(VK_CONTROL, true)])
}

/// A key that does nothing, so Windows lets SuperEditr bring its panel to the front right after the
/// user's shortcut: a process may take the foreground when it sent the last input.
pub fn nudge() -> bool {
    send(&[key(NOTHING, false), key(NOTHING, true)])
}

/// Presses and releases keys in order, as (virtual key, release) pairs: a replayed chord.
pub fn send_keys(keys: &[(u16, bool)]) -> bool {
    let inputs: Vec<INPUT> = keys.iter().map(|&(vk, up)| key(VIRTUAL_KEY(vk), up)).collect();
    send(&inputs)
}

/// Sends again a key press the keyboard hook kept, with its scan code and extended flag, so the app
/// reads it as the key the user pressed.
pub fn press_again(vk: u16, scan: u16, extended: bool) -> bool {
    let mut input = key(VIRTUAL_KEY(vk), false);
    // SAFETY: `key` made a keyboard input, so `ki` is the union's live field.
    unsafe {
        input.Anonymous.ki.wScan = scan;
        let flags = &mut input.Anonymous.ki.dwFlags;
        *flags = if extended {
            *flags | KEYEVENTF_EXTENDEDKEY
        } else {
            KEYBD_EVENT_FLAGS(flags.0 & !KEYEVENTF_EXTENDEDKEY.0)
        };
    }
    send(&[input])
}

/// The keyboard hook's probe: a key no layout assigns, tagged so the hook keeps it from every app.
/// Returns whether Windows took it. Not counted as SuperEditr's own keys for a copy-key watch.
pub fn probe() -> bool {
    let inputs = [tagged(NOTHING, false, PROBE_TAG), tagged(NOTHING, true, PROBE_TAG)];
    // SAFETY: as in `send`.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}
