//! The selection watcher on Linux: AT-SPI's reports of selections, carets and focus in the app in
//! front, turned into the watcher events an automatic suggestion follows ([`WatchEvent`]).
//!
//! macOS watches the user's mouse and keys. A Wayland app sees neither in another app's window,
//! so here the apps themselves report what changed, through the accessibility bus:
//!
//! - **A selection change** may be a selection being made. While the user drags or holds Shift,
//!   an app reports a change at every step and nothing says when the gesture ends, so the
//!   selection counts as finished once no change has come for [`SETTLE`].
//! - **A caret move** is typing or a click that moves it: the user has moved on. An app also moves
//!   its caret with each step of a selection, so a caret move just after a selection change is
//!   part of it.
//! - **Focus moving** to another object, such as another field, is the user moving on too. Focus
//!   arriving at the object whose selection is under way is not: Chromium reports a field's focus
//!   after its selection when both change at once, as when a page or Tab selects a field's text.
//!
//! A click that clears the selection is reported only as a selection change. The automatic review
//! then finds nothing selected and closes the suggestion it was showing (`review.rs`).
//!
//! Only the app in front counts: a background app reporting its own changes (a terminal printing,
//! a web page updating) isn't the user. Nor do SuperEditr's own windows, nor the changes
//! SuperEditr makes itself while it reads with a shortcut or writes a fix ([`super::acting`]).

use super::atspi::Atspi;
use crate::platform::{SelectionGesture, WatchEvent};
use std::time::{Duration, Instant};

/// How long a selection must go unchanged to count as finished. Long enough to bridge the pauses
/// in an ordinary drag, short enough that the suggestion follows the selection.
pub const SETTLE: Duration = Duration::from_millis(450);
/// A caret move this soon after a selection change is the app moving its caret with the selection.
const WITH_SELECTION: Duration = Duration::from_millis(150);

/// What an app in the session reported, as the watcher sorts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    /// Its selection changed.
    Selection,
    /// Its caret moved.
    Caret,
    /// One of its objects got focus.
    Focus,
}

/// A message to the watcher.
#[derive(Debug)]
pub enum Message {
    /// `report` about the object at `path` (third) in the app on accessibility bus name `bus`
    /// (second).
    Report(Report, String, String),
    /// Another app or workspace came to the front: a selection under way belonged to the one left.
    Switched,
}

/// The selection under way, from the reports of the app in front. Pure: the caller supplies the
/// time, and waits until [`Selections::settles_at`] to call [`Selections::due`].
#[derive(Debug, Default)]
pub struct Selections {
    /// When the selection under way counts as finished, if one is.
    settles_at: Option<Instant>,
    /// The last selection change.
    last_change: Option<Instant>,
    /// The object of the last selection change: its bus name and path.
    selecting: Option<(String, String)>,
}

impl Selections {
    /// Takes a report about `object` (bus name and path) from the app in front. Returns what to
    /// tell the review now, if anything.
    pub fn feed(&mut self, report: Report, object: (&str, &str), now: Instant) -> Option<WatchEvent> {
        match report {
            Report::Selection => {
                self.last_change = Some(now);
                self.selecting = Some((object.0.to_string(), object.1.to_string()));
                // The first change of a gesture holds off an automatic review about to start.
                self.settles_at.replace(now + SETTLE).is_none().then_some(WatchEvent::Wait)
            }
            Report::Caret if self.last_change.is_some_and(|at| now.saturating_duration_since(at) < WITH_SELECTION) => {
                None
            }
            // The field being selected getting focus along with its selection: the user hasn't moved on.
            Report::Focus if self.settles_at.is_some() && self.is_selecting(object) => None,
            Report::Caret | Report::Focus => {
                self.settles_at = None;
                Some(WatchEvent::Interaction)
            }
        }
    }

    fn is_selecting(&self, (bus, path): (&str, &str)) -> bool {
        self.selecting.as_ref().is_some_and(|(b, p)| b == bus && p == path)
    }

    /// Forgets a selection under way: another app came to the front.
    pub fn switched(&mut self) {
        *self = Self::default();
    }

    /// When the selection under way counts as finished.
    pub fn settles_at(&self) -> Option<Instant> {
        self.settles_at
    }

    /// The selection under way, once it has gone [`SETTLE`] unchanged: review it now.
    pub fn due(&mut self, now: Instant) -> Option<WatchEvent> {
        self.settles_at.filter(|&at| now >= at)?;
        self.settles_at = None;
        Some(WatchEvent::MaybeSelection { settle: Duration::ZERO, gesture: SelectionGesture::Reported })
    }
}

/// Whether a report from process `from` is the user's doing in the app in front, `front`, rather
/// than another app's, SuperEditr's own windows', or SuperEditr's own reading or writing
/// (`acting`). An unknown process or front window counts as neither.
pub fn counts(from: Option<i32>, front: Option<i32>, own: i32, acting: bool) -> bool {
    !acting && matches!((from, front), (Some(from), Some(front)) if from == front && from != own)
}

/// Runs the watcher for the life of the app, calling `on_event` with each event. `front` is the
/// process whose window is in front, when known.
pub async fn run(
    atspi: &Atspi,
    mut messages: tokio::sync::mpsc::UnboundedReceiver<Message>,
    front: impl Fn() -> Option<i32>,
    acting: impl Fn() -> bool,
    on_event: impl Fn(WatchEvent),
) {
    let own = super::own_pid();
    let mut selections = Selections::default();
    loop {
        let message = match selections.settles_at() {
            Some(at) => tokio::time::timeout_at(tokio::time::Instant::from_std(at), messages.recv()).await.ok(),
            None => Some(messages.recv().await),
        };
        match message {
            // The app has quit.
            Some(None) => return,
            Some(Some(Message::Switched)) => selections.switched(),
            Some(Some(Message::Report(report, bus, path))) => {
                let from = atspi.pid_of(&bus).await.ok();
                if counts(from, front(), own, acting())
                    && let Some(event) = selections.feed(report, (&bus, &path), Instant::now())
                {
                    on_event(event);
                }
            }
            // The selection has settled.
            None => {}
        }
        if let Some(event) = selections.due(Instant::now()) {
            on_event(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(16);
    /// The field the tests select in, and another field in the same app.
    const FIELD: (&str, &str) = (":1.31", "/org/a11y/atspi/accessible/12");
    const OTHER: (&str, &str) = (":1.31", "/org/a11y/atspi/accessible/14");

    /// Feeds `reports`, `STEP` apart from `start`, and returns what each said.
    fn feed(selections: &mut Selections, start: Instant, reports: &[Report]) -> Vec<Option<WatchEvent>> {
        reports.iter().enumerate().map(|(i, &report)| selections.feed(report, FIELD, start + STEP * i as u32)).collect()
    }

    fn settled() -> Option<WatchEvent> {
        Some(WatchEvent::MaybeSelection { settle: Duration::ZERO, gesture: SelectionGesture::Reported })
    }

    #[test]
    fn a_drag_is_reviewed_once_it_stops_changing() {
        let mut selections = Selections::default();
        let start = Instant::now();
        // A GTK or Chromium drag: a selection change and a caret move at each step.
        let steps = [Report::Selection, Report::Caret].repeat(20);
        let events = feed(&mut selections, start, &steps);
        assert_eq!(events[0], Some(WatchEvent::Wait), "a review about to start waits");
        assert!(events[1..].iter().all(Option::is_none), "{events:?}");
        let last = start + STEP * (steps.len() as u32 - 1);
        assert_eq!(selections.settles_at(), Some(last - STEP + SETTLE));
        assert_eq!(selections.due(last), None, "still changing");
        assert_eq!(selections.due(last - STEP + SETTLE), settled());
        assert_eq!(selections.due(last + SETTLE * 2), None, "reviewed once");
    }

    #[test]
    fn a_caret_moved_before_the_selection_changes_still_ends_in_a_review() {
        let mut selections = Selections::default();
        let start = Instant::now();
        let events = feed(&mut selections, start, &[Report::Caret, Report::Selection]);
        assert_eq!(events, [Some(WatchEvent::Interaction), Some(WatchEvent::Wait)]);
        assert_eq!(selections.due(start + STEP + SETTLE), settled());
    }

    #[test]
    fn typing_or_moving_the_caret_is_an_interaction_and_cancels_a_selection() {
        let mut selections = Selections::default();
        let start = Instant::now();
        assert_eq!(selections.feed(Report::Caret, FIELD, start), Some(WatchEvent::Interaction));
        selections.feed(Report::Selection, FIELD, start);
        // Typed over a moment later, before the selection settled.
        let later = start + WITH_SELECTION;
        assert_eq!(selections.feed(Report::Caret, FIELD, later), Some(WatchEvent::Interaction));
        assert_eq!(selections.settles_at(), None);
        assert_eq!(selections.due(later + SETTLE), None);
    }

    #[test]
    fn focus_moving_is_an_interaction_and_cancels_a_selection() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.feed(Report::Selection, FIELD, start);
        assert_eq!(selections.feed(Report::Focus, OTHER, start + STEP), Some(WatchEvent::Interaction));
        assert_eq!(selections.due(start + SETTLE * 2), None);
    }

    #[test]
    fn focus_reported_with_a_fields_selection_is_part_of_it() {
        // Chromium, when a page or Tab selects a field's text: the selection, the caret, then the
        // field getting focus, in one batch.
        let mut selections = Selections::default();
        let start = Instant::now();
        let events = feed(&mut selections, start, &[Report::Selection, Report::Caret, Report::Focus]);
        assert_eq!(events, [Some(WatchEvent::Wait), None, None]);
        assert_eq!(selections.due(start + SETTLE), settled());
        // Once the selection has been reviewed, focus coming back to the field is the user again.
        assert_eq!(selections.feed(Report::Focus, FIELD, start + SETTLE * 2), Some(WatchEvent::Interaction));
    }

    #[test]
    fn a_selection_under_way_is_forgotten_when_another_app_comes_to_the_front() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.feed(Report::Selection, FIELD, start);
        selections.switched();
        assert_eq!(selections.due(start + SETTLE), None);
        assert_eq!(
            selections.feed(Report::Caret, FIELD, start + STEP),
            Some(WatchEvent::Interaction),
            "no selection to go with"
        );
    }

    #[test]
    fn a_new_gesture_after_a_review_holds_off_the_next_one_again() {
        let mut selections = Selections::default();
        let start = Instant::now();
        selections.feed(Report::Selection, FIELD, start);
        assert_eq!(selections.due(start + SETTLE), settled());
        assert_eq!(selections.feed(Report::Selection, FIELD, start + SETTLE * 2), Some(WatchEvent::Wait));
    }

    #[test]
    fn only_the_app_in_front_counts_and_never_supereditr_itself() {
        let own = 1;
        assert!(counts(Some(4242), Some(4242), own, false));
        assert!(!counts(Some(4242), Some(5150), own, false), "a background app");
        assert!(!counts(Some(own), Some(own), own, false), "SuperEditr's own window");
        assert!(!counts(Some(4242), Some(4242), own, true), "SuperEditr reading or writing");
        assert!(!counts(None, Some(4242), own, false), "a process the bus couldn't name");
        assert!(!counts(Some(4242), None, own, false), "no window known to be in front");
    }
}
