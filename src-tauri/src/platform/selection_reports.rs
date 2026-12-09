//! Decides when a selection an app reported is finished, for Windows's selection watcher
//! (`platform::windows::selections`), over plain data, so every platform's tests run it.
//!
//! UI Automation tells SuperEditr that the selection in the app in front changed, and nothing
//! more: a caret move is a selection change too (the selection becomes the caret), and nothing says
//! when a drag or a Shift selection ends. The keyboard hook and the state of the mouse button and
//! Shift fill that in:
//!
//! - **Typing**: a key that types or moves the caret is the user moving on ([`Key::Types`]). The
//!   selection change that follows within [`WITH_KEY`] is that key's caret move, not a selection.
//! - **By hand**: a change made while the mouse button or Shift is held is a drag or a Shift
//!   selection under way. It's finished [`AFTER_RELEASE`] after both are let go: the mouse-up
//!   macOS waits for, and Shift coming up. With Shift held and nothing changing for [`SHIFT_HELD`],
//!   it's finished too, as on macOS.
//! - **Otherwise** (Ctrl+A, a page selecting a field's text, a click's caret move reported after the
//!   button came up), it's finished once it has gone [`SETTLE`] without changing.
//!
//! A selection that turns out to be only a caret is read and found empty, and the automatic
//! suggestion showing closes (`review.rs`): that is how a click in the reviewed field hides it.

use super::{SelectionGesture, WatchEvent};
use std::time::{Duration, Instant};

/// A change made with nothing held counts as finished after this long unchanged: long enough for an
/// app to report the rest of one change, short enough that the suggestion follows Ctrl+A at once.
pub const SETTLE: Duration = Duration::from_millis(300);
/// After the mouse button and Shift are let go, time for the app to report its last change (and for
/// a double-click to become a word).
pub const AFTER_RELEASE: Duration = Duration::from_millis(100);
/// With Shift still held, how long a selection must stay unchanged to count as finished (macOS's
/// `gesture::HELD`).
pub const SHIFT_HELD: Duration = super::gesture::HELD;
/// A selection change this soon after a key that types is that key's caret move.
pub const WITH_KEY: Duration = Duration::from_millis(150);
/// While a selection is being made by hand, how often to look whether the button and Shift are up.
pub const HELD_CHECK: Duration = Duration::from_millis(30);

/// What is held down as a selection change arrives, or as the watcher looks again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    /// The primary mouse button.
    pub button: bool,
    pub shift: bool,
}

impl Held {
    fn any(self) -> bool {
        self.button || self.shift
    }
}

/// What a key the user pressed into the app in front says about its selection
/// (`key_hook::selection_key`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// It types, deletes or moves the caret: the user has moved on.
    Types,
    /// It makes or extends a selection: Shift with an arrow, Home/End or Page Up/Down, or Ctrl+A.
    Selects,
}

/// A selection under way.
#[derive(Debug, Clone, Copy)]
struct Pending {
    last_change: Instant,
    /// Some change was made with the button or Shift held.
    by_hand: bool,
    /// When both were seen let go, for a selection made by hand.
    released: Option<Instant>,
}

/// The selection under way in the app in front. The caller supplies the time and what is held, and
/// calls [`Selections::due`] at [`Selections::check_at`].
#[derive(Debug, Default)]
pub struct Selections {
    pending: Option<Pending>,
    /// When the user last typed a key that moves the caret.
    typed: Option<Instant>,
}

impl Selections {
    /// The selection in the app in front changed. Returns what to tell the review now: the first
    /// change of a selection holds off an automatic review about to start.
    pub fn changed(&mut self, now: Instant, held: Held) -> Option<WatchEvent> {
        if self.typed.is_some_and(|at| now.saturating_duration_since(at) < WITH_KEY) {
            return None;
        }
        let first = self.pending.is_none();
        let pending = self.pending.get_or_insert(Pending { last_change: now, by_hand: false, released: None });
        pending.last_change = now;
        if held.any() {
            pending.by_hand = true;
            pending.released = None;
        }
        first.then_some(WatchEvent::Wait)
    }

    /// The user pressed `key` into the app in front.
    pub fn key(&mut self, key: Key, now: Instant) -> Option<WatchEvent> {
        match key {
            Key::Types => {
                self.pending = None;
                self.typed = Some(now);
                Some(WatchEvent::Interaction)
            }
            // A change that follows is a selection, however soon after typing it comes.
            Key::Selects => {
                self.typed = None;
                None
            }
        }
    }

    /// Forgets a selection under way: another app came to the front.
    pub fn switched(&mut self) {
        *self = Self::default();
    }

    /// When to call [`Selections::due`] next, if a selection is under way: soon and again while it
    /// may still be held, at its settle time otherwise.
    pub fn check_at(&self, now: Instant) -> Option<Instant> {
        let pending = self.pending?;
        Some(if pending.by_hand { now + HELD_CHECK } else { pending.last_change + SETTLE })
    }

    /// The selection under way, if it's finished now with what `held` says is held: review it now.
    /// `held` is asked only for a selection made by hand that is under way.
    pub fn due(&mut self, now: Instant, held: impl FnOnce() -> Held) -> Option<WatchEvent> {
        let pending = self.pending.as_mut()?;
        let finished = if pending.by_hand {
            let held = held();
            if held.button {
                pending.released = None;
                false
            } else if held.shift {
                pending.released = None;
                now >= pending.last_change + SHIFT_HELD
            } else {
                let released = *pending.released.get_or_insert(now);
                now >= released.max(pending.last_change) + AFTER_RELEASE
            }
        } else {
            now >= pending.last_change + SETTLE
        };
        if !finished {
            return None;
        }
        self.pending = None;
        Some(WatchEvent::MaybeSelection { settle: Duration::ZERO, gesture: SelectionGesture::Reported })
    }
}

/// How long the selection watcher waits before asking UI Automation again after it refused to
/// report selections: [`RETRY_FIRST`], doubling with each refusal up to [`RETRY_MOST`].
pub const RETRY_FIRST: Duration = Duration::from_millis(500);
/// The longest wait between asks.
pub const RETRY_MOST: Duration = Duration::from_secs(30);

/// When to ask UI Automation again to report selections, while automatic suggestions are on and it
/// has refused. A refusal right after SuperEditr starts would otherwise leave automatic suggestions
/// silently off until the next start.
#[derive(Debug, Default)]
pub struct Retry {
    /// Refusals since the last success.
    refusals: u32,
    at: Option<Instant>,
}

impl Retry {
    /// UI Automation refused at `now`: the wait before the next ask.
    pub fn refused(&mut self, now: Instant) -> Duration {
        let wait = RETRY_FIRST.saturating_mul(1 << self.refusals.min(16)).min(RETRY_MOST);
        self.refusals = self.refusals.saturating_add(1);
        self.at = Some(now + wait);
        wait
    }

    /// UI Automation agreed: how many refusals came before.
    pub fn agreed(&mut self) -> u32 {
        std::mem::take(self).refusals
    }

    /// Automatic suggestions were turned off: no more asks.
    pub fn stop(&mut self) {
        *self = Self::default();
    }

    /// When to ask next, if an ask is waiting.
    pub fn at(&self) -> Option<Instant> {
        self.at
    }

    /// Whether to ask now.
    pub fn due(&self, now: Instant) -> bool {
        self.at.is_some_and(|at| now >= at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(16);
    const NOTHING: Held = Held { button: false, shift: false };
    const BUTTON: Held = Held { button: true, shift: false };
    const SHIFT: Held = Held { button: false, shift: true };

    fn review() -> Option<WatchEvent> {
        Some(WatchEvent::MaybeSelection { settle: Duration::ZERO, gesture: SelectionGesture::Reported })
    }

    #[test]
    fn a_drag_is_reviewed_once_the_button_comes_up() {
        let mut selections = Selections::default();
        let start = Instant::now();
        let events: Vec<_> = (0..20).map(|i| selections.changed(start + STEP * i, BUTTON)).collect();
        assert_eq!(events[0], Some(WatchEvent::Wait), "a review about to start waits");
        assert!(events[1..].iter().all(Option::is_none), "{events:?}");
        let last = start + STEP * 19;
        // A pause in the drag, the button still down: never finished.
        assert_eq!(selections.check_at(last), Some(last + HELD_CHECK), "looks again soon");
        assert_eq!(selections.due(last + SETTLE * 10, || BUTTON), None);
        let up = last + SETTLE * 10;
        assert_eq!(selections.due(up, || NOTHING), None, "just let go");
        assert_eq!(selections.due(up + AFTER_RELEASE - STEP, || NOTHING), None);
        assert_eq!(selections.due(up + AFTER_RELEASE, || NOTHING), review());
        assert_eq!(selections.due(up + SETTLE * 2, || NOTHING), None, "reviewed once");
        assert_eq!(selections.check_at(up), None);
    }

    #[test]
    fn a_change_reported_just_after_the_button_came_up_is_waited_for() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.changed(start, BUTTON);
        let up = start + STEP;
        assert_eq!(selections.due(up, || NOTHING), None);
        // The app reports its last change after the mouse-up, as a double-click's word.
        assert_eq!(selections.changed(up + STEP, NOTHING), None);
        assert_eq!(selections.due(up + AFTER_RELEASE, || NOTHING), None, "counted from the last change");
        assert_eq!(selections.due(up + STEP + AFTER_RELEASE, || NOTHING), review());
    }

    #[test]
    fn a_shift_selection_is_reviewed_when_shift_comes_up_or_stays_held_unchanged() {
        let mut selections = Selections::default();
        let start = Instant::now();
        assert_eq!(selections.key(Key::Selects, start), None);
        selections.changed(start + STEP, SHIFT);
        selections.changed(start + STEP * 2, SHIFT);
        assert_eq!(selections.due(start + STEP * 3, || SHIFT), None);
        let up = start + STEP * 4;
        assert_eq!(selections.due(up, || NOTHING), None);
        assert_eq!(selections.due(up + AFTER_RELEASE, || NOTHING), review());

        let mut held = Selections::default();
        held.changed(start, SHIFT);
        assert_eq!(held.due(start + SHIFT_HELD - STEP, || SHIFT), None);
        assert_eq!(held.due(start + SHIFT_HELD, || SHIFT), review(), "Shift held, nothing changing");
    }

    #[test]
    fn a_change_with_nothing_held_settles_first() {
        // Ctrl+A, or a page selecting a field's text.
        let mut selections = Selections::default();
        let start = Instant::now();
        assert_eq!(selections.changed(start, NOTHING), Some(WatchEvent::Wait));
        assert_eq!(selections.check_at(start), Some(start + SETTLE));
        assert_eq!(selections.due(start + SETTLE - STEP, || NOTHING), None);
        assert_eq!(selections.changed(start + STEP, NOTHING), None, "still changing");
        assert_eq!(selections.due(start + SETTLE, || NOTHING), None);
        assert_eq!(selections.due(start + STEP + SETTLE, || NOTHING), review());
    }

    #[test]
    fn typing_is_an_interaction_that_cancels_a_selection_and_its_caret_moves_are_no_selection() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.changed(start, NOTHING);
        assert_eq!(selections.key(Key::Types, start + STEP), Some(WatchEvent::Interaction));
        assert_eq!(selections.due(start + SETTLE * 2, || NOTHING), None, "cancelled");
        // The key's own caret move, even with Shift held for a capital letter.
        assert_eq!(selections.changed(start + STEP * 2, SHIFT), None);
        assert_eq!(selections.check_at(start + STEP * 2), None, "nothing under way");
        // A change well after the key is the user's again.
        let later = start + STEP + WITH_KEY;
        assert_eq!(selections.changed(later, NOTHING), Some(WatchEvent::Wait));
        assert_eq!(selections.due(later + SETTLE, || NOTHING), review());
    }

    #[test]
    fn a_selecting_key_right_after_typing_still_selects() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.key(Key::Types, start);
        selections.key(Key::Selects, start + STEP);
        assert_eq!(selections.changed(start + STEP * 2, SHIFT), Some(WatchEvent::Wait));
        assert_eq!(selections.due(start + STEP * 3 + AFTER_RELEASE, || NOTHING), None, "just let go");
        assert_eq!(selections.due(start + STEP * 3 + AFTER_RELEASE * 2, || NOTHING), review());
    }

    #[test]
    fn a_selection_under_way_is_forgotten_when_another_app_comes_to_the_front() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.changed(start, BUTTON);
        selections.switched();
        assert_eq!(selections.due(start + SETTLE, || NOTHING), None);
        assert_eq!(selections.changed(start + STEP, NOTHING), Some(WatchEvent::Wait), "a new selection");
    }

    #[test]
    fn what_is_held_is_read_only_for_a_selection_made_by_hand() {
        let unread = || -> Held { panic!("read the mouse button and Shift") };
        let mut selections = Selections::default();
        let start = Instant::now();
        assert_eq!(selections.due(start, unread), None, "nothing under way");
        selections.changed(start, NOTHING);
        assert_eq!(selections.due(start + SETTLE, unread), review(), "Ctrl+A settles by time alone");
    }

    #[test]
    fn a_new_selection_after_a_review_holds_off_the_next_one_again() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.changed(start, NOTHING);
        assert_eq!(selections.due(start + SETTLE, || NOTHING), review());
        assert_eq!(selections.changed(start + SETTLE * 2, BUTTON), Some(WatchEvent::Wait));
    }

    #[test]
    fn a_refusal_is_asked_again_ever_less_often_until_it_works_or_stops() {
        let mut retry = Retry::default();
        let start = Instant::now();
        assert_eq!(retry.at(), None, "nothing to ask before a refusal");
        assert!(!retry.due(start));
        assert_eq!(retry.refused(start), RETRY_FIRST);
        assert!(!retry.due(start + RETRY_FIRST - STEP));
        assert!(retry.due(start + RETRY_FIRST));
        let waits: Vec<_> = (0..10).map(|_| retry.refused(start)).collect();
        assert_eq!(waits[0], RETRY_FIRST * 2, "doubles");
        assert_eq!(waits[1], RETRY_FIRST * 4);
        assert_eq!(*waits.last().unwrap(), RETRY_MOST, "never waits longer than this");
        assert_eq!(retry.at(), Some(start + RETRY_MOST));
        assert_eq!(retry.agreed(), 11, "the refusals before it worked");
        assert_eq!(retry.at(), None, "nothing more to ask");
        assert_eq!(retry.refused(start), RETRY_FIRST, "a later refusal starts over");
        retry.stop();
        assert_eq!(retry.at(), None, "turned off: no more asks");
        assert_eq!(retry.agreed(), 0);
    }
}
