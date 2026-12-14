//! SuperEditr's own changes to another app's selection or text, for Linux's and Windows's selection
//! watchers: the app reports such a change as it reports the user's, and its reports can still
//! arrive a moment after the change ends, so the watcher sets them aside. Each platform keeps its
//! own [`OwnChanges`] in a static.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long after SuperEditr changes an app's selection or text the app's reports of it may still
/// arrive. The selection watcher takes none of them for the user's.
const ECHO: Duration = Duration::from_millis(400);

/// How many of SuperEditr's own changes to another app's selection or text are under way, and when
/// the last one ended.
pub(super) struct OwnChanges(Mutex<(usize, Option<Instant>)>);

impl OwnChanges {
    pub(super) const fn new() -> Self {
        Self(Mutex::new((0, None)))
    }

    /// Starts one change, which lasts until the [`Change`] returned is dropped.
    pub(super) fn begin(&'static self) -> Change {
        super::lock(&self.0).0 += 1;
        Change(self)
    }

    /// Whether SuperEditr is changing another app's selection or text, or did a moment ago.
    pub(super) fn acting(&self) -> bool {
        let (running, ended) = *super::lock(&self.0);
        running > 0 || ended.is_some_and(|at| at.elapsed() < ECHO)
    }
}

/// One of SuperEditr's own changes to another app, while it lasts.
pub(super) struct Change(&'static OwnChanges);

impl Drop for Change {
    fn drop(&mut self) {
        let mut acting = super::lock(&self.0.0);
        acting.0 = acting.0.saturating_sub(1);
        acting.1 = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supereditrs_own_changes_and_their_echo_arent_the_users() {
        // This test's own, so no other test's changes count.
        static CHANGES: OwnChanges = OwnChanges::new();
        assert!(!CHANGES.acting());
        let first = CHANGES.begin();
        let second = CHANGES.begin();
        assert!(CHANGES.acting());
        drop(first);
        assert!(CHANGES.acting(), "the other is still under way");
        drop(second);
        assert!(CHANGES.acting(), "its reports may still be arriving");
        crate::platform::lock(&CHANGES.0).1 = Some(Instant::now() - ECHO);
        assert!(!CHANGES.acting());
    }
}
