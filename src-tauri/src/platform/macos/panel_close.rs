//! When the review panel has closed and the app has its keyboard, so a replacement can start.
//!
//! The panel is hidden on the main thread while the replacement starts on a worker. A panel that
//! never had keyboard focus leaves nothing to hand back, so the replacement goes ahead as soon as
//! it is hidden. One that had it (for typing an instruction, after a click on it, or where the
//! keyboard tap can't run) gives the app a moment to take it back.

use crate::platform::lock;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The longest a replacement waits after the panel starts closing.
const LIMIT: Duration = Duration::from_millis(40);

static PANEL: Closing = Closing::new();

/// The panel is about to be hidden.
pub fn panel_closing() {
    PANEL.begin();
}

/// The panel has been hidden. `had_keyboard` is whether it had keyboard focus until then.
pub fn panel_closed(had_keyboard: bool) {
    PANEL.finish(had_keyboard);
}

/// Returns once the panel has closed and the app has its keyboard, or after [`LIMIT`].
pub(super) fn wait() {
    PANEL.wait(LIMIT);
}

struct Closing {
    /// When the panel started closing. None once there is nothing to wait for.
    since: Mutex<Option<Instant>>,
    finished: Condvar,
}

impl Closing {
    const fn new() -> Self {
        Self { since: Mutex::new(None), finished: Condvar::new() }
    }

    fn begin(&self) {
        *lock(&self.since) = Some(Instant::now());
    }

    fn finish(&self, had_keyboard: bool) {
        // Nothing says when the app has its keyboard back, so then the wait runs to its limit.
        if !had_keyboard {
            *lock(&self.since) = None;
            self.finished.notify_all();
        }
    }

    fn wait(&self, limit: Duration) {
        let since = lock(&self.since);
        let Some(began) = *since else { return };
        let left = limit.saturating_sub(began.elapsed());
        let _ = self.finished.wait_timeout_while(since, left, |since| since.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Far longer than any test here waits when it shouldn't.
    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn a_panel_that_never_had_the_keyboard_is_waited_for_only_until_it_closes() {
        let panel = Closing::new();
        panel.begin();
        let started = Instant::now();
        std::thread::scope(|threads| {
            threads.spawn(|| panel.wait(LONG));
            panel.finish(false);
        });
        assert!(started.elapsed() < LONG / 2, "{:?}", started.elapsed());
    }

    #[test]
    fn a_panel_that_had_the_keyboard_is_waited_for_to_the_limit() {
        let panel = Closing::new();
        let started = Instant::now();
        panel.begin();
        panel.finish(true);
        panel.wait(LIMIT);
        assert!(started.elapsed() >= LIMIT, "{:?}", started.elapsed());
        panel.wait(LIMIT);
        assert!(started.elapsed() < LONG, "the limit counts from when the panel started closing");
    }

    #[test]
    fn a_panel_still_closing_is_waited_for_no_longer_than_the_limit() {
        let panel = Closing::new();
        let started = Instant::now();
        panel.begin();
        panel.wait(LIMIT);
        assert!(started.elapsed() >= LIMIT && started.elapsed() < LONG, "{:?}", started.elapsed());
    }

    #[test]
    fn with_no_panel_closing_there_is_no_wait() {
        let started = Instant::now();
        Closing::new().wait(LONG);
        assert!(started.elapsed() < LONG / 2);
    }
}
