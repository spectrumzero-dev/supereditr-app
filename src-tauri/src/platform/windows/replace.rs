//! The replace chain: puts a fix where the selection was, or says why it didn't.
//!
//! 1. **Check**: only a known-safe capture is written, in the same window and process, still not
//!    running as administrator.
//! 2. **Focus handshake**: the window comes back to the front and its focused element compares
//!    equal to the captured one, within about 250 ms, or nothing is written. A Chromium browser
//!    that hasn't said which element has focus by then gets up to three seconds to answer.
//! 3. **Range check**: the selection's ends still equal the captured range (`CompareEndpoints`), with
//!    the same text and the same text around it. Any change is stale: the user moved on, or two
//!    identical sentences could be confused. SuperEditr never searches for the text elsewhere.
//!    A fix the same as the selected text, line endings aside, is then in the field already, so it
//!    counts as applied and nothing is pasted: a paste would leave nothing to confirm it by.
//! 4. **Paste**, as one clipboard transaction: snapshot (or keep the clipboard and stop), check
//!    again, write the fix while the clipboard is still the snapshot's, release the user's
//!    modifiers, read the field's text, check once more (the window, the selection, and that the
//!    clipboard still holds the fix) and send Ctrl+V. A field whose text can't be read then gets
//!    nothing: its paste couldn't be confirmed. A copy the user makes meanwhile stays on the
//!    clipboard, and nothing is pasted. When the user chose to replace anyway after a snapshot
//!    couldn't be completed, there is no snapshot: the fix is written over whatever is there, and
//!    stays on the clipboard afterwards. Every other step is the same. In a web page or an
//!    Electron app the fix also goes on as HTML (`HTML Format`), when HTML can hold it exactly,
//!    with the formatting UI Automation reported for the selection: headings, lists, quotes,
//!    links, bold, italics and code. A rich editor such as ProseMirror or Lexical pastes plain
//!    text with the formatting at the selection's start, so without it a selection starting in
//!    inline code would turn the whole fix into code, and a list would become paragraphs.
//!
//!    A proofread of formatted text in a web field, with a few changes, is pasted change by change
//!    instead, last first: each change's words are selected through the field's own search
//!    (`FindText`, then `Select`), the change goes on the clipboard as plain text, the selection is
//!    read back until it shows those words (a busy Chromium reports the one before for a while),
//!    and Ctrl+V pastes it over only those words, so the formatting around them is never
//!    rewritten. Every place is checked against the document before anything is written,
//!    and each change is read back as a whole paste is (step 5), with the same patience and
//!    later check.
//!    Once a change is written there's no going back: a later failure reports a partial fix.
//! 5. **Verify** through a freshly fetched element, polled for up to a second: the document holds
//!    the fix at the captured offset with the same text around it. A no-break space counts as a
//!    space, and line endings as line endings, however the app writes them. While the document still
//!    reads exactly as it did before Ctrl+V, the paste hasn't landed, even if the fix is there: a fix
//!    that only removes the end of the text is there from the start.
//!    A Chromium browser gets three seconds: on a slow machine, a freshly started one can take more
//!    than a second to answer. When the time runs out while UI Automation is still waiting on the
//!    app's answer, that answer gets one later check of its own.
//! 6. **Restore** the clipboard only after a verified paste with a snapshot, and only while it's still
//!    SuperEditr's. After an unverified paste it isn't restored: a Ctrl+V still queued would paste
//!    the user's old clipboard into the field. Once the fix is seen in the field, the Ctrl+V has
//!    been acted on, so a paste verified by the later check restores the clipboard too.

use super::capture::{Class, Key, Services};
use super::clipboard::{self, Incomplete, Limits, Raw, Restore, Snapshot, WriteError};
use super::uia::{CONTEXT, CallError, Calls, Field, ReadError};
use super::window::WindowRef;
use super::{Capture, Source, trace};
use crate::platform::{PlatformError, ReplaceMode, ReplaceOutcome, log_lines};
use std::time::{Duration, Instant};
use supereditr_core::policy::{self, Os, Patience, Selection};
use supereditr_core::rich::{self, Run, Step};

/// How long the window and its field get to come back after the panel had focus. The focused
/// element arrived 17–61 ms after the window in measurements.
const FOCUS_WAIT: Duration = Duration::from_millis(if cfg!(test) { 40 } else { 250 });
/// How long that wait lasts at most for a Chromium browser that isn't answering which element has
/// focus ([`Patience::for_app`]). One that's busy with its page can take over a second and a half.
const CHROMIUM_FOCUS_WAIT: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 3000 });
/// How long a paste gets to show up. The slowest measured app took 84 ms.
const PASTE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 1000 });
/// How long a paste into a Chromium browser gets to show up ([`Patience::for_app`]): on a slow test
/// machine, a freshly started Chrome or Edge took longer than [`PASTE_WAIT`] to answer the read back.
const CHROMIUM_PASTE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 3000 });
/// When the paste check runs out of time while UI Automation is still waiting on the app, how long
/// that answer gets: one later check, so a paste that landed is still confirmed and the clipboard
/// given back.
const LATE_ANSWER: Duration = Duration::from_millis(if cfg!(test) { 120 } else { 1500 });
/// A read back isn't started with less time than this: it would only time out.
const LEAST_CALL: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 100 });
const POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 15 });
/// How long a field that answers without its text gets to answer again.
const NO_TEXT_WAIT: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 200 });
/// One UI Automation call's limit within the chain.
const CALL: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1500 });
/// The most writes a proofread applied in place takes. Each costs up to a quarter of a second, so
/// more replaces the whole selection, which is one paste.
const MAX_WRITES: usize = 4;
/// How long an editor gets to notice that its selection moved, before a paste over it. One editor
/// (Slate) handles selection changes at most once in 100 ms, and pastes at its old caret until it
/// has: in a browser, some pastes 90 ms after the selection moved went to the wrong place; none did
/// from 100 ms on, on a slowed or busy page too.
const SELECTION_SETTLE: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 120 });
/// How long a selection may read as it did before the words to fix were selected, before they are
/// selected again.
const RESELECT: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 300 });

/// What becomes of the user's clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clip {
    /// Put aside before the paste and given back after it; nothing is pasted if it can't be.
    Restore,
    /// The user chose to replace anyway: the fix is written over the clipboard and stays there.
    Leave,
}

/// `proofread` says `text` is a proofread of the selection, which a web field's formatting lets
/// apply change by change.
pub fn replace<R: Raw>(
    services: &Services<'_, R>,
    capture: &Capture,
    text: &str,
    proofread: bool,
    clip: Clip,
    mode: ReplaceMode<'_>,
) -> ReplaceOutcome {
    let started = Instant::now();
    let outcome = attempt(services, capture, text, proofread, clip, mode);
    trace(format_args!(
        "{}",
        crate::platform::log_lines::Replaced {
            app: &capture.bundle_id,
            anyway: clip == Clip::Leave,
            outcome: &outcome,
            took: started.elapsed(),
        }
    ));
    outcome
}

/// Brings the window back and waits until its captured field has focus again.
/// The error describes a failure for capture.log.
///
/// The wait is for focus to move, so a Chromium browser's time spent not answering doesn't count
/// against it, up to [`CHROMIUM_FOCUS_WAIT`]. One that answers that another element has focus isn't
/// waited for any longer.
pub fn hand_back<R: Raw>(
    services: &Services<'_, R>,
    app: &str,
    window: WindowRef,
    field: &Field,
) -> Result<(), String> {
    let desktop = services.desktop;
    let in_front = || desktop.foreground() == Some(window);
    let patience = Patience { total: FOCUS_WAIT, call: CALL, retry_unanswered: false }
        .for_app(policy::is_chromium_browser(Os::Windows, app), CHROMIUM_FOCUS_WAIT);
    let mut calls = Calls::new(app, "returning focus to the field");
    let mut last = "never asked";
    let requests = if in_front() { Vec::new() } else { desktop.bring_to_front(window) };
    let refused = requests.last().is_some_and(|&(took_it, _)| !took_it);
    let started = Instant::now();
    let mut until = FOCUS_WAIT;
    loop {
        if refused {
            break;
        }
        if in_front() {
            let left = patience.total.saturating_sub(started.elapsed());
            let limit = if patience.retry_unanswered { patience.call.min(left) } else { patience.call };
            let asked = Instant::now();
            let answer = calls.time(|| services.fields.focused_is(field.token, limit.max(LEAST_CALL)));
            last = match answer {
                Ok(true) => return Ok(()),
                Ok(false) => "another element has focus",
                Err(ref error) => error.summary(),
            };
            if patience.retry_unanswered {
                until = match answer {
                    Err(ReadError::Call(CallError::Timeout | CallError::Wedged)) => started.elapsed() + FOCUS_WAIT,
                    _ => until + asked.elapsed(),
                }
                .min(patience.total);
            }
        }
        if started.elapsed() >= until {
            break;
        }
        std::thread::sleep(POLL);
    }
    let front = match desktop.foreground() {
        None => "no window".to_string(),
        Some(front) if front == window => "the reviewed window".into(),
        Some(front) => {
            let class = desktop.window_class(front);
            match desktop.image_name(front.pid) {
                _ if front.pid == window.pid => format!("another window of {app} ({class})"),
                _ if front.pid == std::process::id() => format!("SuperEditr ({class})"),
                Some(image) => format!("{image} ({class})"),
                None => format!("an unknown program ({class})"),
            }
        }
    };
    let state = desktop.window_state(window);
    let requested = match requests.is_empty() {
        true => "already in front".to_string(),
        false => requests
            .iter()
            .map(|(took_it, took)| format!("{} in {took:?}", if *took_it { "accepted" } else { "refused" }))
            .collect::<Vec<_>>()
            .join(", then "),
    };
    Err(format!(
        "in front: {front}; the reviewed window is {state}; bringing it forward: {requested}; {calls}; the last: {last}"
    ))
}

/// Whether the window is still in front and the selection still exactly the captured one. The
/// window is checked again after the selection: reading it takes a few milliseconds, in which the
/// user can switch to another window.
fn unchanged<R: Raw>(services: &Services<'_, R>, window: WindowRef, field: &Field) -> Result<(), PlatformError> {
    let in_front = || services.desktop.foreground() == Some(window);
    if !in_front() {
        return Err(PlatformError::FocusNotReturned);
    }
    let selection = same_selection(services, field);
    if !in_front() {
        return Err(PlatformError::FocusNotReturned);
    }
    selection
}

/// Chromium can answer without its field's text for a moment after its window comes back to the
/// front, as it does for a capture's first reads, so a read that finds no text is tried again briefly.
fn same_selection<R: Raw>(services: &Services<'_, R>, field: &Field) -> Result<(), PlatformError> {
    let started = Instant::now();
    let mut read = services.fields.recheck(field.token, CALL);
    while matches!(read, Err(ReadError::NoText)) && started.elapsed() < NO_TEXT_WAIT {
        std::thread::sleep(POLL);
        read = services.fields.recheck(field.token, CALL);
    }
    match read {
        Ok(now)
            if policy::selection_unchanged(
                now.same_element && now.ranges == 1 && now.same_endpoints,
                Selection::with_context(&field.text[..], &field.before[..], &field.after[..]),
                Selection::with_context(&now.text[..], &now.before[..], &now.after[..]),
            ) =>
        {
            Ok(())
        }
        Ok(_) | Err(ReadError::Gone) => Err(PlatformError::Stale),
        Err(_) => Err(PlatformError::CopyOnly),
    }
}

fn attempt<R: Raw>(
    services: &Services<'_, R>,
    capture: &Capture,
    text: &str,
    proofread: bool,
    clip: Clip,
    mode: ReplaceMode<'_>,
) -> ReplaceOutcome {
    let copy_only = |error| mode.refusal(error);
    let unchecked_selection = |error| {
        if mode.is_quick_fix() { ReplaceOutcome::FocusMoved } else { copy_only(error) }
    };
    if let Err(error) = mode.check() {
        return copy_only(error);
    }
    let (Some(window), Some(field)) = (capture.window, capture.field.as_ref()) else {
        return copy_only(PlatformError::CopyOnly);
    };
    if capture.source != Source::Uia || !capture.editable || capture.class != Some(Class::KnownSafe) {
        return copy_only(PlatformError::CopyOnly);
    }
    // A paste of plain text into a web editor makes plain paragraphs: a list, a quote or a link
    // whose place in the text isn't known would be lost.
    if web_field(field) && field.formatting_unread {
        trace(format_args!("paste {}: nothing written: the formatting couldn’t be read", capture.bundle_id));
        return copy_only(PlatformError::FormattingUnread);
    }
    if mode.is_quick_fix() && services.desktop.foreground() != Some(window) {
        return ReplaceOutcome::FocusMoved;
    }
    if !services.desktop.alive(window) || services.desktop.elevated(window.pid) {
        return copy_only(PlatformError::CopyOnly);
    }
    if !mode.is_quick_fix() && hand_back(services, &capture.bundle_id, window, field).is_err() {
        return copy_only(PlatformError::FocusNotReturned);
    }
    // Coming back can move the caret or the selection.
    if let Err(error) = unchanged(services, window, field) {
        return unchecked_selection(error);
    }
    if line_feeds(text) == line_feeds(&capture.text) {
        trace(format_args!("replace: the fix is the same as the text, so nothing is pasted"));
        return ReplaceOutcome::Applied;
    }
    let snapshot = match clip {
        Clip::Leave => None,
        Clip::Restore => match services.clipboard.snapshot(&Limits::default()) {
            Ok(snapshot) => Some(snapshot),
            Err(why) => return ReplaceOutcome::ClipboardKept(not_restorable(&why)),
        },
    };
    // Reading a slow clipboard can take a while, and the user may have moved on meanwhile.
    if let Err(error) = unchanged(services, window, field) {
        return refuse(services, snapshot.as_ref(), None, unchecked_selection(error));
    }
    // Formatting UI Automation reported goes back with the text: a web editor makes plain
    // paragraphs of plain text, so a heading, a list, a code block, bold or a link would be lost.
    let formatting = field.rich.as_ref().filter(|rich| web_field(field) && rich.formatted(&capture.text));
    if let (Some(snapshot), Some(root)) = (&snapshot, formatting)
        && let Some((planned, changes)) = plan(capture, field, root, text, proofread)
    {
        let mut ours = None;
        match in_place(services, capture, window, field, (&planned, changes), snapshot, &mut ours, mode) {
            InPlace::Untouched => {}
            InPlace::Stopped(outcome) => return refuse(services, Some(snapshot), ours, outcome),
            InPlace::WriteFailed(outcome) => return outcome,
            // The paste may still land late. The fix stays on the clipboard rather than the user's
            // copy coming back, so a late paste can't insert their old clipboard instead.
            InPlace::Unlanded(outcome) => return outcome,
            // Every Ctrl+V was seen to land, so none is still queued: the clipboard comes back
            // even if the whole fix doesn't read back in time.
            InPlace::Done => {
                let landed = shows(services, &capture.bundle_id, field, "reading the paste back", |document| {
                    holds(document, field, text)
                })
                .is_some();
                if let Some(ours) = ours {
                    give_back(services, Some(snapshot), ours);
                }
                return match landed {
                    true => ReplaceOutcome::Applied,
                    false => ReplaceOutcome::Uncertain(PlatformError::Unverified),
                };
            }
        }
    }
    let pasted = windows_line_endings(text);
    // Formatting that can't be written as HTML isn't replaced by plain paragraphs, which would lose
    // it as surely: the fix goes as text, and the log says so.
    let html = match formatting {
        Some(root) => rich::html(&capture.text, root, text),
        None if web_field(field) => clipboard::html_paragraphs(text),
        None => None,
    };
    if formatting.is_some() {
        trace(format_args!("{}", log_lines::PastedFormatting { app: &capture.bundle_id, html: html.is_some() }));
    } else if web_field(field) {
        trace(format_args!(
            "replace: the fix goes on the clipboard as text{}",
            if html.is_some() { " and HTML" } else { " only: HTML would change its spaces" }
        ));
    }
    if let Err(error) = mode.check() {
        return refuse(services, snapshot.as_ref(), None, copy_only(error));
    }
    let written = match &snapshot {
        Some(snapshot) => services.clipboard.write_text(snapshot.sequence, &pasted, html.as_deref(), snapshot),
        None => services.clipboard.write_text_anyway(&pasted, html.as_deref()),
    };
    let ours = match written {
        Ok(ours) => ours,
        Err(WriteError::Changed) => {
            // The user copied something since the snapshot: theirs stays, and nothing is pasted.
            return newer_copy();
        }
        Err(error) => {
            if snapshot.is_some() {
                let outcome = copy_only(PlatformError::ReplaceFailed);
                return match error {
                    // SuperEditr emptied the clipboard and put it back, which moved its number too.
                    WriteError::Failed => outcome,
                    _ => refuse(services, snapshot.as_ref(), None, outcome),
                };
            }
            // Nothing was written, and a copy would fail the same way: the panel offers the fix.
            let why = match error {
                WriteError::Held => Incomplete::Held(services.clipboard.holder()).to_string(),
                _ => "Your clipboard couldn’t be written".to_string(),
            };
            return ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(format!(
                "{why}, so SuperEditr didn’t paste. Copy the suggestion from here."
            )));
        }
    };
    // The user may still hold the apply key's modifiers, and waiting for them takes time in which
    // they can switch windows or copy, so the last checks come after it, right before the paste.
    if let Err(error) = mode.check() {
        return refuse(services, snapshot.as_ref(), Some(ours), copy_only(error));
    }
    services.desktop.release_modifiers();
    // Before the checks, since reading a long or busy field takes time in which the user can act.
    let before = match text_before_paste(services, &capture.bundle_id, field) {
        Ok(before) => before,
        Err(error) => {
            let error = match error {
                ReadError::Gone => PlatformError::Stale,
                _ => PlatformError::CopyOnly,
            };
            return refuse(services, snapshot.as_ref(), Some(ours), unchecked_selection(error));
        }
    };
    if let Err(error) = unchanged(services, window, field) {
        return refuse(services, snapshot.as_ref(), Some(ours), unchecked_selection(error));
    }
    if services.clipboard.sequence() != ours {
        // A copy since SuperEditr wrote the clipboard is what Ctrl+V would paste. It's the user's:
        // it stays, and nothing is pasted.
        return newer_copy();
    }
    if let Err(error) = mode.check() {
        return refuse(services, snapshot.as_ref(), Some(ours), copy_only(error));
    }
    if !services.desktop.send_ctrl(Key::V) {
        return refuse(services, snapshot.as_ref(), Some(ours), copy_only(PlatformError::ReplaceFailed));
    }
    let landed = shows(services, &capture.bundle_id, field, "reading the paste back", |document| {
        document != before && holds(document, field, text)
    });
    if landed.is_some() {
        give_back(services, snapshot.as_ref(), ours);
        ReplaceOutcome::Applied
    } else {
        // The suggestion stays on the clipboard: restoring could let a late Ctrl+V paste the old one.
        ReplaceOutcome::Uncertain(PlatformError::Unverified)
    }
}

/// One write of a proofread applied in place: units `start..end` of the document, which hold
/// `old`, become `new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub start: usize,
    pub end: usize,
    pub old: Vec<u16>,
    pub new: String,
}

/// Where `step` is in the document, as UTF-16 units: the run of the selection's text in its
/// element that holds it, from `text`, the selection's text, which starts at unit `start`.
pub fn place(text: &str, start: usize, runs: &[Run], step: &Step) -> Option<(usize, usize)> {
    let run = runs.iter().find(|run| {
        run.object == step.object && run.offset <= step.start && step.end <= run.offset + (run.end - run.start)
    })?;
    let from = run.start + (step.start - run.offset);
    let to = from + (step.end - step.start);
    let units = |chars: usize| text.chars().take(chars).map(char::len_utf16).sum::<usize>();
    (to <= text.chars().count()).then(|| (start + units(from), start + units(to)))
}

/// The writes that apply `text` in place, last first, and how many changes they make, when it is
/// a proofread of a few local changes that lie in text the read placed and take at most
/// [`MAX_WRITES`] writes. None says to replace the whole selection.
fn plan(
    capture: &Capture,
    field: &Field,
    root: &rich::Node,
    text: &str,
    proofread: bool,
) -> Option<(Vec<Planned>, usize)> {
    let whole = |why: &dyn std::fmt::Display| {
        trace(format_args!("{}", log_lines::PastedWhole { app: &capture.bundle_id, why }));
        None
    };
    let edits = match supereditr_core::edits::plan(&capture.text, text, proofread, &capture.protected()) {
        Ok(edits) if edits.is_empty() => return None,
        Ok(edits) => edits,
        Err(why) => return whole(&why),
    };
    let Some(steps) = rich::steps(&capture.text, root, &field.runs, &edits) else {
        return whole(&"a change isn’t inside one element’s text");
    };
    if steps.len() > MAX_WRITES {
        return whole(&log_lines::TooManyWrites { changes: edits.len(), writes: steps.len(), max: MAX_WRITES });
    }
    let planned = steps.iter().map(|step| {
        let (start, end) = place(&capture.text, field.start, &field.runs, step)?;
        Some(Planned { start, end, old: step.old.encode_utf16().collect(), new: step.new.clone() })
    });
    match planned.collect::<Option<Vec<_>>>() {
        Some(planned) => Some((planned, edits.len())),
        None => whole(&"a change isn’t inside one element’s text"),
    }
}

/// How applying a proofread in place ended.
enum InPlace {
    /// Every change is written.
    Done,
    /// Nothing was written and the selection is as captured: the whole selection can be replaced.
    Untouched,
    Stopped(ReplaceOutcome),
    /// The clipboard didn't take a change, and the failed write already put the user's back.
    WriteFailed(ReplaceOutcome),
    /// A change was pasted but didn't show up in time: the paste may still land late.
    Unlanded(ReplaceOutcome),
}

/// Applies a proofread as `plan`'s writes, last first, so the places of those still to come don't
/// move: each selects the words it changes, puts the change on the clipboard, checks the selection
/// is still on them, pastes and reads the document back. `ours` is the clipboard's sequence number
/// once SuperEditr has written it.
#[allow(clippy::too_many_arguments)]
fn in_place<R: Raw>(
    services: &Services<'_, R>,
    capture: &Capture,
    window: WindowRef,
    field: &Field,
    plan: (&[Planned], usize),
    snapshot: &Snapshot,
    ours: &mut Option<u32>,
    mode: ReplaceMode<'_>,
) -> InPlace {
    let (writes, changes) = plan;
    let started = Instant::now();
    let app = capture.bundle_id.as_str();
    let patience = paste_patience(app);
    let mut calls = Calls::new(app, "applying a proofread in place");
    let untouched = |why: &str| {
        trace(format_args!("{}", log_lines::PastedWhole { app: &capture.bundle_id, why: &why }));
        InPlace::Untouched
    };
    let in_front = || services.desktop.foreground() == Some(window);
    // Every place is checked before anything is written.
    let Ok(document) = ask(patience, &mut calls, |limit| services.fields.document(field.token, limit)) else {
        trace(format_args!("replace: {calls}"));
        return untouched("the field’s text couldn’t be read");
    };
    let holds = |start: usize, end: usize, text: &[u16]| document.get(start..end) == Some(text);
    if !holds(field.start, field.end, &field.text) || !writes.iter().all(|w| holds(w.start, w.end, &w.old)) {
        return untouched("the field’s text doesn’t line up with the changes");
    }
    // The field's search must find every change's words before the first is written: one it
    // couldn't select after another had landed would leave the proofread half applied. Writes go
    // last first and paste plain text, so the text before each place is as it is now.
    for (i, write) in writes.iter().enumerate() {
        if let Err(error) =
            ask(patience, &mut calls, |limit| services.fields.placeable(field.token, write.start, write.end, limit))
        {
            trace(format_args!("replace: {calls}"));
            trace(format_args!("replace: {app}: finding write {} of {}: {error:?}", i + 1, writes.len()));
            return untouched("the field’s search didn’t find the words to fix");
        }
    }
    let mut expected = document.clone();
    // The document as it last read: before the first paste, then with each change so far.
    let mut latest = document;
    for (i, write) in writes.iter().enumerate() {
        let stopped = |why: &str| {
            trace(format_args!(
                "paste {}: applied in place partly: {i} of {} writes, then {why}",
                capture.bundle_id,
                writes.len()
            ));
            // With nothing applied, the first write may still have landed unseen.
            ReplaceOutcome::Uncertain(match i {
                0 => PlatformError::Unverified,
                applied => PlatformError::Partial { applied, total: writes.len() },
            })
        };
        // Before the first paste nothing is written, and the outcome is a refusal.
        let refusal = |error: PlatformError, why: &str| match i {
            0 => {
                trace(format_args!("paste {}: nothing written: {why}", capture.bundle_id));
                mode.refusal(error)
            }
            _ => stopped(why),
        };
        let refused = |error: PlatformError, why: &str| InPlace::Stopped(refusal(error, why));
        if let Err(error) = mode.check() {
            return refused(error, "the review ended");
        }
        if !in_front() {
            return refused(PlatformError::FocusNotReturned, "another window came to the front");
        }
        // Where the selection is before the words are selected: one that still reads so afterwards
        // was moved by nobody, so selecting the words again can't undo what the user did.
        let before = ask(patience, &mut calls, |limit| services.fields.selection(field.token, limit)).ok();
        if let Err(error) =
            ask(patience, &mut calls, |limit| services.fields.select(field.token, write.start, write.end, limit))
        {
            trace(format_args!("replace: {calls}"));
            trace(format_args!("replace: {app}: selecting write {} of {}: {error:?}", i + 1, writes.len()));
            if i > 0 {
                return InPlace::Stopped(stopped("the words to fix couldn’t be selected"));
            }
            // Nothing is written yet. If the selection is still the captured one, all of it can be
            // replaced instead.
            return match unchanged(services, window, field) {
                Ok(()) => untouched("the field’s search didn’t select the words to fix"),
                Err(error) => refused(error, "the selection may have moved"),
            };
        }
        let new = windows_line_endings(&write.new);
        match services.clipboard.write_text(ours.unwrap_or(snapshot.sequence), &new, None, snapshot) {
            Ok(sequence) => *ours = Some(sequence),
            // The user copied something since: theirs stays, and nothing more is pasted.
            Err(WriteError::Changed) if i == 0 => return InPlace::Stopped(newer_copy()),
            Err(WriteError::Changed) => return InPlace::Stopped(stopped("something newer was copied")),
            Err(WriteError::Failed) => {
                return InPlace::WriteFailed(refusal(
                    PlatformError::ReplaceFailed,
                    "the clipboard didn’t take the fix",
                ));
            }
            Err(WriteError::Held) => {
                return refused(PlatformError::ReplaceFailed, "another program was using the clipboard");
            }
        }
        if i == 0 {
            services.desktop.release_modifiers();
        }
        std::thread::sleep(SELECTION_SETTLE);
        // A busy Chromium selects the words at once but goes on reporting the selection before
        // until the page tells UI Automation of the change, which took longer than the settle on a
        // slow test machine. Only the words read as selected let the paste go ahead.
        let words = (write.start, write.end);
        let waiting = Instant::now();
        let mut asked = waiting;
        let selected = loop {
            let selected = ask(patience, &mut calls, |limit| services.fields.selection(field.token, limit));
            if selected == Ok(words)
                || selected == Err(ReadError::Gone)
                || !in_front()
                || waiting.elapsed() >= patience.total
            {
                break selected;
            }
            // Edge answered a request to select the second change's words, made right after the
            // first change's paste, and never acted on it: the caret stayed where the paste left it
            // for the whole wait. Nothing is pasted yet, so the words are selected again.
            if let (Ok(now), Some(before)) = (selected.clone(), before)
                && now == before
                && asked.elapsed() >= RESELECT
            {
                // Offsets only: capture.log holds no text.
                trace(format_args!(
                    "replace: {app}: write {} of {}: the selection still read {}..{} {:?} after {}..{} was selected; selecting again",
                    i + 1,
                    writes.len(),
                    now.0,
                    now.1,
                    waiting.elapsed(),
                    write.start,
                    write.end,
                ));
                let again = ask(patience, &mut calls, |limit| {
                    services.fields.select(field.token, write.start, write.end, limit)
                });
                if again.is_err() {
                    break selected;
                }
                asked = Instant::now();
                std::thread::sleep(SELECTION_SETTLE);
                continue;
            }
            std::thread::sleep(POLL);
        };
        if selected != Ok(words) || !in_front() {
            trace(format_args!("replace: {calls}"));
            // Offsets only: capture.log holds no text.
            trace(format_args!(
                "replace: {app}: write {} of {}: the selection read {selected:?} for {}..{} after {:?}; the window {} in front",
                i + 1,
                writes.len(),
                write.start,
                write.end,
                waiting.elapsed(),
                if in_front() { "was" } else { "wasn’t" }
            ));
            return refused(PlatformError::Stale, "the selection moved off the words to fix");
        }
        if let Err(error) = mode.check() {
            return refused(error, "the review ended");
        }
        if *ours != Some(services.clipboard.sequence()) {
            return match i {
                0 => InPlace::Stopped(newer_copy()),
                _ => InPlace::Stopped(stopped("something newer was copied")),
            };
        }
        if !in_front() {
            return refused(PlatformError::FocusNotReturned, "another window came to the front");
        }
        if !services.desktop.send_ctrl(Key::V) {
            return refused(PlatformError::ReplaceFailed, "the paste couldn’t be sent");
        }
        expected.splice(write.start..write.end, write.new.encode_utf16());
        let wanted = normal(&expected);
        // Each change is read back as a whole paste is, with the same patience and later check.
        // One that reads the same, such as a space for a no-break space, still changes the document.
        let landed = |now: &[u16]| now != latest && normal(now) == wanted;
        match shows(services, app, field, "reading a change back", landed) {
            Some(now) => latest = now,
            None => return InPlace::Unlanded(stopped("a change didn’t land")),
        }
    }
    trace(format_args!("replace: {calls}"));
    trace(format_args!(
        "{}",
        log_lines::PastedInPlace {
            app: &capture.bundle_id,
            changes,
            writes: writes.len(),
            ms: started.elapsed().as_millis(),
        }
    ));
    InPlace::Done
}

/// Nothing was pasted because the clipboard couldn't be put aside. The message is the one shown
/// where the panel can't offer to replace anyway (a quick fix); the panel shows its own.
fn not_restorable(why: &Incomplete) -> PlatformError {
    PlatformError::ClipboardUnrestorable(format!("{why}, so SuperEditr didn’t paste. Copy the suggestion from here."))
}

/// Nothing was pasted because the user copied something while the fix was being written. Their copy
/// stays on the clipboard, so the suggestion isn't put there: the panel offers it to copy.
fn newer_copy() -> ReplaceOutcome {
    ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(
        "You copied something just now, so SuperEditr didn’t paste and left your copy on the clipboard. Copy the suggestion from here."
            .into(),
    ))
}

/// A field in a web page or an Electron app, whose editor may paste HTML.
fn web_field(field: &Field) -> bool {
    field.framework.eq_ignore_ascii_case("Chrome")
}

/// Ends a replacement that pasted nothing and gives the user's clipboard back. `ours` is the
/// clipboard's sequence number once SuperEditr has written it. A copy-only outcome puts the
/// suggestion on the clipboard, which would lose what the user copied meanwhile: then the
/// suggestion stays on screen instead.
fn refuse<R: Raw>(
    services: &Services<'_, R>,
    snapshot: Option<&Snapshot>,
    ours: Option<u32>,
    outcome: ReplaceOutcome,
) -> ReplaceOutcome {
    // Giving the clipboard back moves its number too, so this is read first.
    let copied =
        ours.or(snapshot.map(|snapshot| snapshot.sequence)).is_some_and(|last| services.clipboard.sequence() != last);
    // And the user can copy right after that read, which giving it back notices.
    let kept = ours.is_some_and(|ours| give_back(services, snapshot, ours) == Some(Restore::Newer));
    match outcome {
        ReplaceOutcome::CopyOnly(_) if copied || kept => newer_copy(),
        outcome => outcome,
    }
}

/// Puts the user's clipboard back, when it was put aside, unless something newer than SuperEditr's
/// write (`ours`) is on it.
fn give_back<R: Raw>(services: &Services<'_, R>, snapshot: Option<&Snapshot>, ours: u32) -> Option<Restore> {
    let restored = services.clipboard.restore(snapshot?, ours);
    if restored != Restore::Restored {
        trace(format_args!("replace: the clipboard {restored:?}"));
    }
    Some(restored)
}

/// CF_UNICODETEXT's line endings.
fn windows_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// `text` with every line ending, a carriage return alone included, as a line feed.
fn line_feeds(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Text as compared after a paste: line endings as `\n`, and a no-break space as a space.
fn normal(text: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            0x0D => {
                out.push(0x0A);
                if text.get(i + 1) == Some(&0x0A) {
                    i += 1;
                }
            }
            0xA0 => out.push(0x20),
            unit => out.push(unit),
        }
        i += 1;
    }
    out
}

/// Whether `document` holds `text` where the captured selection began, with the captured text on
/// either side. Offsets are UTF-16 units, as UI Automation counts them.
pub fn holds(document: &[u16], field: &Field, text: &str) -> bool {
    let start = field.start.min(document.len());
    let at = normal(&document[..start]).len();
    let doc = normal(document);
    let before = normal(&field.before);
    let wanted: Vec<u16> = text.encode_utf16().collect();
    let expected = [before.as_slice(), &normal(&wanted), &normal(&field.after)].concat();
    // The captured context is at most CONTEXT units, so it starts that far back at most.
    let Some(from) = at.checked_sub(before.len()) else { return false };
    debug_assert!(before.len() <= CONTEXT + 1);
    doc.get(from..).is_some_and(|rest| rest.starts_with(&expected))
}

/// What the latest read back found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadBack {
    /// The app answered, without the fix where it was pasted (yet).
    NotThere,
    /// The call timed out, or found UI Automation still waiting on an earlier one.
    NoAnswer,
}

/// How long a paste into `app` gets to show up, and each UI Automation call around it.
fn paste_patience(app: &str) -> Patience {
    Patience { total: PASTE_WAIT, call: CALL, retry_unanswered: false }
        .for_app(policy::is_chromium_browser(Os::Windows, app), CHROMIUM_PASTE_WAIT)
}

/// One UI Automation call with `patience`: a Chromium browser's call that times out, or finds UI
/// Automation still waiting on an earlier one, is made again while its time lasts.
fn ask<T>(
    patience: Patience,
    calls: &mut Calls,
    call: impl Fn(Duration) -> Result<T, ReadError>,
) -> Result<T, ReadError> {
    let started = Instant::now();
    loop {
        let left = patience.total.saturating_sub(started.elapsed());
        let limit = match patience.retry_unanswered {
            true => patience.call.min(left),
            false => patience.call,
        };
        match calls.time(|| call(limit.max(LEAST_CALL))) {
            Err(ReadError::Call(CallError::Timeout | CallError::Wedged))
                if patience.retry_unanswered && started.elapsed() + POLL + LEAST_CALL < patience.total =>
            {
                std::thread::sleep(POLL)
            }
            result => return result,
        }
    }
}

/// The field's whole text just before a paste, which tells afterwards whether the app has acted on it.
/// An answer without the text is asked for again briefly, as in [`same_selection`].
fn text_before_paste<R: Raw>(services: &Services<'_, R>, app: &str, field: &Field) -> Result<Vec<u16>, ReadError> {
    let started = Instant::now();
    let mut calls = Calls::new(app, "reading the field before the paste");
    let read = loop {
        let read = ask(paste_patience(app), &mut calls, |limit| services.fields.document(field.token, limit));
        if read != Err(ReadError::NoText) || started.elapsed() >= NO_TEXT_WAIT {
            break read;
        }
        std::thread::sleep(POLL);
    };
    if let Err(error) = &read {
        trace(format_args!("replace: nothing pasted, the field’s text couldn’t be read: {}; {calls}", error.summary()));
    }
    read
}

/// The field's document once it passes `check` after a paste, or None: read back until the app's
/// paste wait runs out, and then, if the app hadn't answered the latest read back, once more when it
/// does, within [`LATE_ANSWER`].
fn shows<R: Raw>(
    services: &Services<'_, R>,
    app: &str,
    field: &Field,
    step: &str,
    check: impl Fn(&[u16]) -> bool,
) -> Option<Vec<u16>> {
    let started = Instant::now();
    let patience = paste_patience(app);
    let mut calls = Calls::new(app, step);
    let read_back =
        |calls: &mut Calls, limit: Duration| match calls.time(|| services.fields.document(field.token, limit)) {
            Ok(document) if check(&document) => Ok(document),
            Err(ReadError::Call(CallError::Timeout | CallError::Wedged)) => Err(ReadBack::NoAnswer),
            _ => Err(ReadBack::NotThere),
        };
    let last = loop {
        // A Chromium browser's call may use what's left of its wait. Any other app's call keeps
        // its own limit, which can run past the wait: an app that answers each read back a little
        // after the wait would otherwise never be answered in time.
        let limit = match patience.retry_unanswered {
            true => patience.call.min(patience.total.saturating_sub(started.elapsed())),
            false => patience.call,
        };
        let found = match read_back(&mut calls, limit.max(LEAST_CALL)) {
            Ok(document) => {
                trace(format_args!("replace: verified in {:?}; {calls}", started.elapsed()));
                return Some(document);
            }
            Err(found) => found,
        };
        if started.elapsed() >= patience.total {
            break found;
        }
        std::thread::sleep(POLL);
    };
    if last == ReadBack::NoAnswer {
        // The paste may well have landed, with the app slow to say so. One answer decides: a
        // call refused while UI Automation still waits on the earlier one is no answer yet.
        let late = Instant::now();
        loop {
            let left = LATE_ANSWER.saturating_sub(late.elapsed());
            match read_back(&mut calls, left.max(LEAST_CALL)) {
                Ok(document) => {
                    trace(format_args!("replace: verified late, in {:?}; {calls}", started.elapsed()));
                    return Some(document);
                }
                Err(ReadBack::NoAnswer) if late.elapsed() < LATE_ANSWER => std::thread::sleep(POLL),
                Err(_) => break,
            }
        }
    }
    trace(format_args!("replace: not verified in {:?}; {calls}", started.elapsed()));
    None
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn a_paste_that_lands_is_applied_and_the_clipboard_comes_back() {
        let world = World::new("notepad.exe").with_document("Rhyan said their going too the store.", "their going");
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["Ctrl+V"]);
        assert_eq!(world.document(), "Rhyan said they’re going too the store.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
        assert!(world.clipboard_has_html());
        assert_eq!(world.focus_requests(), 1);
    }

    #[test]
    fn a_web_field_gets_the_fix_as_html_too_and_a_native_one_doesnt() {
        let mut web = field("Rhyan said their going.");
        web.framework = "Chrome".into();
        let world = World::new("chrome.exe").with_field(web).select(11, 22).pasting_late();
        let capture = world.capture(true).unwrap();
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Uncertain(_)));
        let html = String::from_utf8(world.clipboard_html().expect("an HTML version")).unwrap();
        assert!(html.contains("<!--StartFragment-->they’re going<!--EndFragment-->"), "{html}");

        let world = World::new("notepad.exe").with_document("Rhyan said their going.", "their going").pasting_late();
        let capture = world.capture(true).unwrap();
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Uncertain(_)));
        assert_eq!(world.clipboard_html(), None, "a native field gets plain text only");
    }

    #[test]
    fn a_web_field_paste_with_html_lands_and_the_clipboard_comes_back() {
        let mut web = field("Rhyan said their going.");
        web.framework = "Chrome".into();
        let world = World::new("chrome.exe").with_field(web).select(11, 22);
        let capture = world.capture(true).unwrap();
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.document(), "Rhyan said they’re going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_chromium_browser_slow_to_show_a_paste_is_verified_and_the_clipboard_comes_back() {
        // On a slow machine, the paste landed in a freshly started browser, but reading it back took
        // longer than the usual paste wait.
        let world = World::new("chrome.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.read_back_takes(CALL + Duration::from_millis(50));
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.document(), "Rhyan said they’re going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_chromium_browser_that_never_shows_a_paste_is_uncertain_within_its_limit() {
        let world = World::new("chrome.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.read_back_never_answers();
        let started = Instant::now();
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Uncertain(_)));
        let took = started.elapsed();
        assert!(took < (CHROMIUM_PASTE_WAIT + LATE_ANSWER) * 2, "{took:?}");
        // A Ctrl+V still queued would paste whatever is on the clipboard: the fix stays there.
        assert_eq!(world.clipboard_text().as_deref(), Some("they’re going"));
    }

    #[test]
    fn a_read_back_answered_after_the_paste_wait_is_checked_once_more() {
        // The app answers the read back only after the paste wait: the later check sees the fix,
        // so the Ctrl+V was acted on and the user's clipboard can come back.
        let world = World::new("notepad.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.read_back_takes(PASTE_WAIT + Duration::from_millis(70));
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn an_app_that_answers_every_read_back_after_the_paste_wait_is_verified_in_one_call() {
        // Each read back takes longer than the paste wait but less than one call's limit: the first
        // call is waited for, rather than given up at the end of the wait and asked again.
        let world = World::new("notepad.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.every_read_back_takes(CALL - Duration::from_millis(5));
        assert!(PASTE_WAIT < CALL - Duration::from_millis(5));
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.document(), "Rhyan said they’re going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_later_check_that_doesnt_find_the_fix_leaves_it_on_the_clipboard() {
        let world = World::new("notepad.exe").with_document("Rhyan said their going.", "their going").pasting_late();
        let capture = world.capture(true).unwrap();
        world.read_back_takes(PASTE_WAIT + Duration::from_millis(70));
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Uncertain(_)));
        assert_eq!(world.clipboard_text().as_deref(), Some("they’re going"));
    }

    #[test]
    fn offsets_count_utf16_units_past_emoji() {
        let world = World::new("chrome.exe").with_document("👋🏽 Brynlee: teh notes 🎉 are in.", "teh");
        let capture = world.capture(true).unwrap();
        assert_eq!(capture.field.as_ref().unwrap().start, "👋🏽 Brynlee: ".encode_utf16().count());
        assert!(matches!(world.replace(&capture, "the"), ReplaceOutcome::Applied));
        assert_eq!(world.document(), "👋🏽 Brynlee: the notes 🎉 are in.");
    }

    #[test]
    fn a_window_that_doesnt_come_back_is_copy_only_and_nothing_is_touched() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their").refusing_focus();
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::FocusNotReturned)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
    }

    #[test]
    fn a_browser_slow_to_say_which_field_has_focus_still_gets_the_fix() {
        // The browser stays in front the whole time, and only UI Automation's answer is late.
        let world = World::new("msedge.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.focus_check_takes(CALL + Duration::from_millis(50));
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.focus_requests(), 0, "already in front");
        assert_eq!(world.document(), "They’re going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_browser_still_answering_another_call_when_focus_is_checked_still_gets_the_fix() {
        let world = World::new("msedge.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.busy_with_another_call(FOCUS_WAIT * 3);
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.document(), "They’re going.");
    }

    #[test]
    fn a_browser_that_never_says_which_field_has_focus_gets_nothing() {
        let world = World::new("msedge.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.focus_check_never_answers();
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::FocusNotReturned)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
        let why = world.hand_back(&capture).unwrap_err();
        assert!(why.starts_with("in front: the reviewed window; the reviewed window is visible; "), "{why}");
        assert!(why.ends_with("; the last: still waiting on an earlier call"), "{why}");
    }

    #[test]
    fn a_browser_with_another_control_focused_gets_nothing_without_the_longer_wait() {
        let world = World::new("msedge.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.focus_another_control();
        let started = Instant::now();
        let why = world.hand_back(&capture).unwrap_err();
        assert!(started.elapsed() < CHROMIUM_FOCUS_WAIT, "{:?}", started.elapsed());
        assert!(why.ends_with("; the last: another element has focus"), "{why}");
        assert!(matches!(world.replace(&capture, "They’re"), ReplaceOutcome::CopyOnly(_)));
        assert!(world.keys_sent().is_empty());
    }

    #[test]
    fn a_refused_window_says_so_and_names_what_is_in_front() {
        let world = World::new("msedge.exe").with_document("Their going.", "Their").refusing_focus();
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        let why = world.hand_back(&capture).unwrap_err();
        assert!(why.starts_with("in front: SuperEditr ("), "{why}");
        assert!(why.contains("bringing it forward: refused in "), "{why}");
        assert!(why.contains(": 0 UI Automation calls "), "{why}");
        assert!(!why.contains("Their"), "none of the user's text: {why}");
        world.other_window_in_front();
        let why = world.hand_back(&capture).unwrap_err();
        assert!(why.starts_with("in front: an unknown program ("), "{why}");
    }

    #[test]
    fn quick_fix_keeps_focus_and_clipboard_after_the_user_switches_windows() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.other_window_in_front();
        assert!(matches!(world.quick_fix(&capture, "They’re"), ReplaceOutcome::FocusMoved));
        assert_eq!(world.focus_requests(), 0);
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
        assert_eq!(world.document(), "Their going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
        assert!(matches!(world.replace(&capture, "They’re"), ReplaceOutcome::Applied));
        assert_eq!(world.focus_requests(), 1);
    }

    #[test]
    fn quick_fix_writes_in_the_focused_window_without_requesting_focus() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        assert!(matches!(world.quick_fix(&capture, "They’re"), ReplaceOutcome::Applied));
        assert_eq!(world.focus_requests(), 0);
        assert_eq!(world.document(), "They’re going.");
    }

    #[test]
    fn a_quick_fix_cancelled_before_the_paste_returns_the_clipboard() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        let run = std::sync::Arc::new(crate::platform::QuickFix::new(Instant::now() + Duration::from_secs(5)));
        let old = run.clone();
        world.while_modifiers_held(move |_| old.cancel());
        assert!(matches!(world.quick_fix_run(&capture, "They’re", &run), ReplaceOutcome::Cancelled));
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.document(), "Their going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_focus_return_that_moves_the_selection_is_stale() {
        let world = World::new("notepad.exe").with_document("Their going there.", "Their");
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        world.on_focus_select(0, 5 + 1);
        assert!(matches!(world.replace(&capture, "They’re"), ReplaceOutcome::CopyOnly(PlatformError::Stale)));
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
    }

    #[test]
    fn the_second_of_two_identical_sentences_is_told_apart() {
        let text = "Kyndal sent teh report. Kyndal sent teh report.";
        let second = text.rfind("teh").unwrap();
        let world = World::new("notepad.exe").with_document(text, "").select(second, second + 3);
        let capture = world.capture(true).unwrap();
        // The user selects the same word in the first sentence instead.
        let first = text.find("teh").unwrap();
        world.select_now(first, first + 3);
        assert!(matches!(world.replace(&capture, "the"), ReplaceOutcome::CopyOnly(PlatformError::Stale)));
        assert_eq!(world.document(), text);
        // Back on the second: only the second changes.
        world.select_now(second, second + 3);
        assert!(matches!(world.replace(&capture, "the"), ReplaceOutcome::Applied));
        assert_eq!(world.document(), "Kyndal sent teh report. Kyndal sent the report.");
    }

    #[test]
    fn a_selection_changed_during_a_slow_snapshot_is_stale_and_nothing_is_pasted() {
        let world = World::new("notepad.exe").with_document("Their going there.", "Their");
        let capture = world.capture(true).unwrap();
        world.during_snapshot_select(6, 11);
        assert!(matches!(world.replace(&capture, "They’re"), ReplaceOutcome::CopyOnly(PlatformError::Stale)));
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn an_incomplete_snapshot_keeps_the_clipboard_and_pastes_nothing() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.clipboard_too_big();
        let outcome = world.replace(&capture, "They’re");
        assert!(
            matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardUnrestorable(_))),
            "the panel can offer to replace anyway: {outcome:?}"
        );
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
    }

    #[test]
    fn a_stalled_clipboard_owner_is_given_up_on_and_the_clipboard_left_free() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.clipboard_owner_stalls(Duration::from_secs(3));
        let started = Instant::now();
        let outcome = world.replace(&capture, "They’re");
        assert!(started.elapsed() < Duration::from_secs(2), "the snapshot's deadline holds: {:?}", started.elapsed());
        assert!(
            matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardUnrestorable(_))),
            "{outcome:?}"
        );
        assert!(world.keys_sent().is_empty());
        assert!(world.clipboard_is_free(), "another app can copy while the owner is still stalled");
    }

    #[test]
    fn a_clipboard_reader_slow_to_start_still_puts_the_clipboard_aside_and_applies() {
        // A smoke run applied a review in Notepad just after SuperEditr's own windows had their
        // renderers stopped. The snapshot's reader hadn't opened the clipboard by the deadline, and
        // the notice blamed the clipboard's owner, which was SuperEditr itself.
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        let limits = Limits::default();
        world.clipboard_reader_starts_after(limits.open_wait + limits.deadline + Duration::from_millis(50));
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.document(), "They’re going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"), "the clipboard comes back");
    }

    #[test]
    fn replacing_anyway_pastes_without_a_snapshot_and_leaves_the_fix_on_the_clipboard() {
        let world = World::new("notepad.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.clipboard_owner_stalls(Duration::from_secs(3));
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::ClipboardKept(_)));
        let reads = world.clipboard_reads();
        world.put_panel_in_front();
        let outcome = world.replace_anyway(&capture, "they’re going");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.clipboard_reads(), reads, "the clipboard isn't read again");
        assert_eq!(world.keys_sent(), ["Ctrl+V"]);
        assert_eq!(world.document(), "Rhyan said they’re going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("they’re going"), "the fix stays on the clipboard");
        assert_eq!(world.focus_requests(), 1, "the focus handshake still runs");
    }

    #[test]
    fn replacing_anyway_still_checks_focus_the_selection_and_the_paste() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their").refusing_focus();
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        let outcome = world.replace_anyway(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::FocusNotReturned)), "{outcome:?}");
        assert_eq!(world.clipboard_writes(), 0);

        let world = World::new("notepad.exe").with_document("Their going there.", "Their");
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        world.on_focus_select(0, 6);
        assert!(matches!(world.replace_anyway(&capture, "They’re"), ReplaceOutcome::CopyOnly(PlatformError::Stale)));
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);

        let world = World::new("notepad.exe").with_document("Their going.", "Their").pasting_late();
        let capture = world.capture(true).unwrap();
        let outcome = world.replace_anyway(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["Ctrl+V"], "one paste, never a second");
    }

    #[test]
    fn replacing_anyway_while_another_app_holds_the_clipboard_pastes_nothing() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.clipboard.raw().held.store(true, std::sync::atomic::Ordering::SeqCst);
        let outcome = world.replace_anyway(&capture, "They’re");
        match outcome {
            ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(why)) => {
                assert!(why.starts_with("Kyndal’s Notes is holding the clipboard"), "{why}")
            }
            other => panic!("expected the clipboard kept, got {other:?}"),
        }
        assert!(world.keys_sent().is_empty());
    }

    #[test]
    fn a_newer_copy_before_the_write_is_kept_and_nothing_is_pasted() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.user_copies_during_snapshot("Brynlee's newer copy");
        let outcome = world.replace(&capture, "They’re");
        assert!(
            matches!(&outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(why)) if why.starts_with("You copied something")),
            "the suggestion mustn't go on the clipboard over the user's copy: {outcome:?}"
        );
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_text().as_deref(), Some("Brynlee's newer copy"));
    }

    #[test]
    fn a_copy_made_after_the_fix_went_on_the_clipboard_is_kept_and_nothing_is_pasted() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.while_modifiers_held(|world| world.clipboard.raw().copy_from_app("Brynlee's newer copy"));
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_))), "{outcome:?}");
        assert!(world.keys_sent().is_empty(), "Ctrl+V would paste the user's copy");
        assert_eq!(world.document(), "Their going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Brynlee's newer copy"));
    }

    #[test]
    fn a_copy_made_as_the_fix_goes_on_the_clipboard_is_kept_and_nothing_is_pasted() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.user_copies_as_write_closes(1, "Brynlee's newer copy");
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_))), "{outcome:?}");
        assert!(world.keys_sent().is_empty(), "Ctrl+V would paste the user's copy");
        assert_eq!(world.document(), "Their going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Brynlee's newer copy"));

        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.user_copies_as_write_closes(1, "Brynlee's newer copy");
        let outcome = world.replace_anyway(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_))), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_text().as_deref(), Some("Brynlee's newer copy"));
    }

    #[test]
    fn switching_windows_while_the_modifiers_are_held_pastes_nothing_and_gives_the_clipboard_back() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.while_modifiers_held(World::other_window_in_front);
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::FocusNotReturned)), "{outcome:?}");
        assert!(world.keys_sent().is_empty(), "Ctrl+V would go to the other window");
        assert_eq!(world.document(), "Their going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_refused_fix_never_takes_the_clipboard_from_a_newer_copy() {
        // The user copies, then switches windows. Copy-only would put the fix on the clipboard,
        // over that copy.
        fn copy_and_switch(world: &World) {
            world.clipboard.raw().copy_from_app("Kyndal's newer copy");
            world.other_window_in_front();
        }
        let check = |world: &World, outcome: ReplaceOutcome, when: &str| {
            assert!(
                matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_))),
                "{when}: {outcome:?}"
            );
            assert!(world.keys_sent().is_empty(), "{when}");
            assert_eq!(world.clipboard_text().as_deref(), Some("Kyndal's newer copy"), "{when}");
        };

        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.while_modifiers_held(copy_and_switch);
        check(&world, world.replace(&capture, "They’re"), "after the write");

        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.while_modifiers_held(copy_and_switch);
        check(&world, world.replace_anyway(&capture, "They’re"), "replacing anyway");

        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.other_window_in_front_during_snapshot();
        world.user_copies_during_snapshot("Kyndal's newer copy");
        check(&world, world.replace(&capture, "They’re"), "before the write");

        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        world.while_modifiers_held(copy_and_switch);
        check(&world, world.proofread(&capture, FIXED), "in place");
        assert_eq!(world.document(), ORIGINAL);
    }

    #[test]
    fn a_write_the_clipboard_refuses_isnt_taken_for_a_newer_copy() {
        // The failed write empties the clipboard and puts it back, which moves its number as a copy
        // does.
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        *world.clipboard.raw().fail_set.lock().unwrap() = Some(0);
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::ReplaceFailed)), "{outcome:?}");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));

        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        *world.clipboard.raw().fail_set.lock().unwrap() = Some(0);
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::ReplaceFailed)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        clipboard_is_back(&world);
    }

    #[test]
    fn another_window_in_front_after_the_focus_returned_pastes_nothing() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.other_window_in_front_during_snapshot();
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::FocusNotReturned)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_writes(), 0);
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn an_uncertain_paste_that_lands_late_pastes_the_suggestion_once() {
        let world = World::new("notepad.exe").with_document("Rhyan said their going.", "their going").pasting_late();
        let capture = world.capture(true).unwrap();
        let outcome = world.replace(&capture, "they’re going");
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(_)), "{outcome:?}");
        // The app gets to the Ctrl+V after SuperEditr stopped waiting: it pastes what's on the
        // clipboard then, which is still the suggestion, never the user's old clipboard.
        world.paste_now();
        assert_eq!(world.document(), "Rhyan said they’re going.");
        assert_eq!(world.keys_sent(), ["Ctrl+V"], "never tried again");
        assert_eq!(world.clipboard_text().as_deref(), Some("they’re going"));
    }

    #[test]
    fn a_paste_that_cant_be_confirmed_is_uncertain_and_the_clipboard_isnt_restored() {
        let world = World::new("notepad.exe").with_document("Their going.", "Their").pasting_late();
        let capture = world.capture(true).unwrap();
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["Ctrl+V"], "one paste, never a second");
        assert_eq!(
            world.clipboard_text().as_deref(),
            Some("They’re"),
            "a late Ctrl+V must paste the suggestion, not the user's old clipboard"
        );
    }

    #[test]
    fn a_fix_that_only_removes_the_end_of_the_text_isnt_applied_until_the_app_pastes_it() {
        // Nothing follows the selection, so the text before the paste already starts with the fix.
        for (text, selected, fix, fixed) in [
            ("Thanks!!", "Thanks!!", "Thanks!", "Thanks!"),
            (
                "Hi Brynlee, see you tomorrow tomorrow",
                "see you tomorrow tomorrow",
                "see you tomorrow",
                "Hi Brynlee, see you tomorrow",
            ),
        ] {
            let world = World::new("notepad.exe").with_document(text, selected).pasting_late();
            let capture = world.capture(true).unwrap();
            let outcome = world.replace(&capture, fix);
            assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{outcome:?}");
            assert_eq!(world.clipboard_text().as_deref(), Some(fix), "for the Ctrl+V still to be acted on");
            world.paste_now();
            assert_eq!(world.document(), fixed);
        }
    }

    #[test]
    fn a_fix_that_only_removes_the_end_of_the_text_is_waited_for_and_the_clipboard_comes_back() {
        let world = World::new("chrome.exe").with_document("Thanks!!", "Thanks!!").pasting_after(PASTE_WAIT / 2);
        let capture = world.capture(true).unwrap();
        let outcome = world.replace(&capture, "Thanks!");
        world.wait_for_pastes();
        assert_eq!(world.document(), "Thanks!", "never the user's old clipboard");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_fix_the_same_as_the_text_is_applied_with_nothing_pasted() {
        // The field would read the same after the paste as before it, so no paste could be confirmed.
        // An app can end its lines with a carriage return alone, where the fix has a line feed.
        for (text, fix) in [("See you soon.", "See you soon."), ("Hi Kyndal,\rthanks.", "Hi Kyndal,\nthanks.")] {
            let world = World::new("notepad.exe").with_document(text, text);
            let capture = world.capture(true).unwrap();
            let outcome = world.replace(&capture, fix);
            assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
            assert!(world.keys_sent().is_empty(), "nothing pasted");
            assert_eq!(world.clipboard_writes(), 0);
            assert_eq!(world.document(), text);

            // The user has since selected something else: it isn't said to be applied.
            world.select_now(0, 3);
            let outcome = world.replace(&capture, fix);
            assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        }
    }

    #[test]
    fn a_field_that_cant_be_read_just_before_the_paste_gets_nothing() {
        // Without the text from before the paste, nothing tells whether the app has acted on it.
        let world = World::new("notepad.exe").with_document("Their going.", "Their");
        let capture = world.capture(true).unwrap();
        world.text_never_answers_before_a_paste();
        let outcome = world.replace(&capture, "They’re");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::CopyOnly)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.document(), "Their going.");
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_field_that_answers_without_its_text_for_a_moment_is_read_again() {
        let world = World::new("chrome.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.put_panel_in_front();
        world.rechecks_without_text(2);
        assert!(matches!(world.replace(&capture, "they’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.document(), "Rhyan said they’re going.");

        // One that keeps answering without it is copy-only, with nothing pasted.
        let world = World::new("chrome.exe").with_document("Rhyan said their going.", "their going");
        let capture = world.capture(true).unwrap();
        world.rechecks_without_text(usize::MAX);
        let outcome = world.replace(&capture, "they’re going");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::CopyOnly)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
    }

    #[test]
    fn copy_only_captures_are_never_pasted() {
        let world = World::new("soffice.bin").copying("Their going");
        let capture = world.capture(true).unwrap();
        world.clear_keys();
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::CopyOnly(PlatformError::CopyOnly)));
        assert!(world.keys_sent().is_empty());
    }

    const ORIGINAL: &str = "Rhyan 👋🏽 said their going today. Kyndal have read the notes.\n• Apples\n• Pears";
    const FIXED: &str = "Rhyan 👋🏽 said they’re going today. Kyndal has read the notes.\n• Apples\n• Pears";
    /// Another app's private clipboard format, which a restore must bring back too.
    const PRIVATE: u32 = 0xC2A0;

    fn formatted_world() -> World {
        World::new("chrome.exe")
            .with_field(formatted_field(&formatted_paragraph_and_list()))
            .with_private_clipboard_format(PRIVATE, b"QuillPoint private data")
    }

    /// The clipboard is the user's again, with every format it held.
    fn clipboard_is_back(world: &World) {
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
        assert_eq!(world.clipboard_html().as_deref(), Some(&b"<b>Rhyan's own copy</b>"[..]));
        assert_eq!(world.clipboard_format(PRIVATE).as_deref(), Some(&b"QuillPoint private data"[..]));
    }

    fn units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    #[test]
    fn a_web_fields_formatting_is_read_into_the_capture() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        assert_eq!(capture.text, ORIGINAL);
        let field = capture.field.as_ref().unwrap();
        assert!(field.rich.as_ref().is_some_and(|rich| rich.formatted(&capture.text)));
        assert_eq!(field.runs.len(), 9);
    }

    #[test]
    fn a_two_word_proofread_of_formatted_text_changes_only_those_words_one_at_a_time() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.document(), FIXED);
        assert_eq!(world.keys_sent(), ["Ctrl+V", "Ctrl+V"], "one paste per change");
        // Last first, in UTF-16 units past the emoji, each over only its word.
        let have = units("Rhyan 👋🏽 said their going today. Kyndal ");
        let their = units("Rhyan 👋🏽 said ");
        assert_eq!(world.selections(), [(have, have + 4), (their, their + 5)]);
        clipboard_is_back(&world);
    }

    #[test]
    fn a_proofread_of_edges_formatted_document_with_an_empty_paragraph_is_applied_in_place() {
        let (selected, elements) = edge_steps_document();
        let world = World::new("msedge.exe")
            .with_field(web_field_reading(selected, Some(&elements)))
            .with_private_clipboard_format(PRIVATE, b"QuillPoint private data");
        let capture = world.capture(true).unwrap();
        let fixed = selected
            .replacen("teh bold", "the bold", 1)
            .replace("Secend", "Second")
            .replace("realy good news for teh", "really good news for the")
            .replace("you you", "you");
        let outcome = world.proofread(&capture, &fixed);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.document(), fixed);
        assert_eq!(world.keys_sent(), ["Ctrl+V"; 4], "one paste per write, the quote's two changes in one");
        // The code's "teh" is left as it is.
        assert!(world.document().contains("make teh too.") && world.document().contains("let teh = 1;"));
        clipboard_is_back(&world);
    }

    #[test]
    fn formatting_that_cant_be_read_isnt_pasted_over_with_plain_text() {
        let (selected, elements) = edge_steps_document();
        // The elements hold one more item than the selected text: where each list is isn't known.
        let text = selected.replace("\n• Plums", "");
        assert_formatting_protected(&text, Some(&elements));
        assert_formatting_protected(selected, None);
    }

    fn assert_formatting_protected(text: &str, elements: Option<&[super::super::formatting::Element]>) {
        let world = World::new("msedge.exe").with_field(web_field_reading(text, elements));
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, &text.replace("Secend", "Second"));
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::FormattingUnread)), "{outcome:?}");
        assert!(world.keys_sent().is_empty(), "nothing pasted");
        assert_eq!(world.document(), text);
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_whole_paste_of_formatted_text_carries_its_formatting_as_cf_html() {
        let world = formatted_world().pasting_late();
        let capture = world.capture(true).unwrap();
        let outcome = world.replace(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(_)), "{outcome:?}");
        assert_eq!(world.clipboard_text().as_deref(), Some(FIXED.replace('\n', "\r\n").as_str()));
        let payload = world.clipboard_html().expect("an HTML version");
        let html = supereditr_core::cf_html::fragment(&payload).expect("CF_HTML offsets that hold");
        assert!(html.contains("said they’re going <strong>today</strong>."), "{html}");
        assert!(html.contains("<a href=\"https://example.com/notes\">the notes</a>"), "{html}");
        assert!(html.contains("<ul><li>Apples</li><li>Pears</li></ul>"), "{html}");
    }

    #[test]
    fn a_proofread_too_big_to_apply_in_place_is_pasted_whole_with_its_formatting() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        // More changes than are made in place, one of them beside a link.
        let rewritten = "Rhyan 👋🏽 says they’re leaving today. Kyndal read the notes!\n• Red apples\n• Ripe pears";
        let outcome = world.proofread(&capture, rewritten);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["Ctrl+V"]);
        assert_eq!(world.document(), rewritten);
        clipboard_is_back(&world);
    }

    #[test]
    fn a_field_whose_search_wont_select_the_words_gets_the_whole_fix() {
        let world = formatted_world().selecting(Selecting::Refused);
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["Ctrl+V"]);
        assert_eq!(world.document(), FIXED);
        clipboard_is_back(&world);
    }

    #[test]
    fn words_the_fields_search_cant_find_are_known_before_any_change_is_written() {
        // The second change's words can't be selected, as Chromium's stepping can't reach some
        // places. Found out after the first change landed, the proofread would be half applied.
        let their = units("Rhyan 👋🏽 said ");
        let have = units("Rhyan 👋🏽 said their going today. Kyndal ");
        let world = formatted_world().selecting(Selecting::RefusedAt(their));
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.placings(), [(have, have + 4), (their, their + 5)], "every place, before any write");
        assert!(world.selections().is_empty(), "nothing selected change by change");
        assert_eq!(world.keys_sent(), ["Ctrl+V"], "the whole fix, in one paste");
        assert_eq!(world.document(), FIXED);
        clipboard_is_back(&world);
    }

    #[test]
    fn focus_that_moves_to_another_control_in_the_window_before_the_paste_writes_nothing() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        // The user clicks the address bar while still holding the apply key's modifiers: the
        // browser stays in front, and its editor still reports the words selected.
        world.while_modifiers_held(World::focus_another_control);
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty(), "nothing pasted");
        assert_eq!(world.document(), ORIGINAL);
        clipboard_is_back(&world);
    }

    #[test]
    fn formatting_html_cant_hold_goes_as_text_not_as_plain_paragraphs() {
        // A revision with Windows line breaks can't be written over the formatting as HTML; plain
        // paragraphs would drop the list as surely as text does.
        let world = formatted_world().pasting_late();
        let capture = world.capture(true).unwrap();
        let fixed = FIXED.replace('\n', "\r\n");
        let outcome = world.replace(&capture, &fixed);
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(_)), "{outcome:?}");
        assert_eq!(world.clipboard_text().as_deref(), Some(fixed.as_str()));
        assert_eq!(world.clipboard_html(), None, "no HTML version");
    }

    #[test]
    fn a_selection_that_moves_off_the_words_writes_nothing() {
        let world = formatted_world().selecting(Selecting::MovesBack);
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.document(), ORIGINAL);
        clipboard_is_back(&world);
    }

    #[test]
    fn words_the_browser_didnt_select_when_asked_are_selected_again() {
        // Edge answered the request to select the second change's words and left its caret where
        // the first change's paste put it.
        let their = units("Rhyan 👋🏽 said ");
        let world = formatted_world().selecting(Selecting::IgnoredOnceAt(their));
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        let have = units("Rhyan 👋🏽 said their going today. Kyndal ");
        assert_eq!(world.selections(), [(have, have + 4), (their, their + 5), (their, their + 5)]);
        assert_eq!(world.keys_sent(), ["Ctrl+V", "Ctrl+V"]);
        assert_eq!(world.document(), FIXED);
        clipboard_is_back(&world);
    }

    #[test]
    fn a_selection_the_browser_reports_late_is_waited_for() {
        // A busy Chrome selects the words at once but goes on reporting the selection before for a
        // few reads: nothing moved it, so the change is pasted once the words read as selected.
        let world = formatted_world().selecting(Selecting::ReportsLate(3));
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["Ctrl+V", "Ctrl+V"]);
        assert_eq!(world.document(), FIXED);
        clipboard_is_back(&world);
    }

    #[test]
    fn a_change_that_doesnt_land_after_one_that_did_is_a_partial_fix() {
        let world = formatted_world().landing_pastes(1);
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, FIXED);
        assert!(
            matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Partial { applied: 1, total: 2 })),
            "{outcome:?}"
        );
        assert_eq!(world.document(), ORIGINAL.replace("have", "has"));
        // The second paste may still land: the fix it pastes stays on the clipboard.
        assert_eq!(world.clipboard_text().as_deref(), Some("they’re"));
    }

    /// A web field whose proofread changes only a no-break space, which reads as a space afterwards.
    fn no_break_space_world() -> World {
        let paragraph = vec![web_text(NO_BREAK, false), web_text("today", true), web_text(".", false)];
        World::new("chrome.exe").with_field(formatted_field(&[web_element(50026, "paragraph", paragraph)]))
    }
    const NO_BREAK: &str = "Kyndal said\u{A0}hello to Rhyan ";

    #[test]
    fn a_change_that_reads_the_same_isnt_applied_until_the_app_pastes_it() {
        let fixed = "Kyndal said hello to Rhyan today.";
        let world = no_break_space_world().pasting_late();
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, fixed);
        assert_eq!(world.selections().len(), 1, "pasted on its own");
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{outcome:?}");
        world.paste_now();
        assert_eq!(world.document(), fixed, "never the user's old clipboard");

        let world = no_break_space_world();
        let capture = world.capture(true).unwrap();
        let outcome = world.proofread(&capture, fixed);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.document(), fixed);
        assert_eq!(world.clipboard_text().as_deref(), Some("Rhyan's own copy"));
    }

    #[test]
    fn a_copy_made_as_a_change_goes_on_the_clipboard_is_kept_and_never_pasted() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        world.user_copies_as_write_closes(1, "Brynlee's newer copy");
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_))), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.document(), ORIGINAL);
        assert_eq!(world.clipboard_text().as_deref(), Some("Brynlee's newer copy"));

        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        world.user_copies_as_write_closes(2, "Brynlee's newer copy");
        let outcome = world.proofread(&capture, FIXED);
        assert!(
            matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Partial { applied: 1, total: 2 })),
            "{outcome:?}"
        );
        assert_eq!(world.keys_sent(), ["Ctrl+V"], "only the first change");
        assert_eq!(world.document(), ORIGINAL.replace("have", "has"));
        assert_eq!(world.clipboard_text().as_deref(), Some("Brynlee's newer copy"));
    }

    #[test]
    fn a_clipboard_that_refuses_a_later_change_is_given_back() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        // Each change makes two sets: the text and the format that keeps it out of clipboard
        // history. Failing the third set refuses the second change's text.
        *world.clipboard.raw().fail_set.lock().unwrap() = Some(2);
        let outcome = world.proofread(&capture, FIXED);
        assert!(
            matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Partial { applied: 1, total: 2 })),
            "{outcome:?}"
        );
        assert_eq!(world.document(), ORIGINAL.replace("have", "has"));
        clipboard_is_back(&world);
    }

    #[test]
    fn a_change_a_chromium_browser_shows_only_after_its_paste_wait_is_confirmed_by_the_later_check() {
        // The read back after the first paste times out at the end of the browser's paste wait, and
        // UI Automation stays busy until the app answers: the later check sees the change, so the
        // second change is made and the user's clipboard comes back.
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        world.read_back_after_paste_takes(1, CHROMIUM_PASTE_WAIT + Duration::from_millis(50));
        let outcome = world.proofread(&capture, FIXED);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.document(), FIXED);
        assert_eq!(world.keys_sent(), ["Ctrl+V", "Ctrl+V"]);
        clipboard_is_back(&world);
    }

    #[test]
    fn a_change_never_read_back_after_one_that_was_is_a_partial_fix_left_on_the_clipboard() {
        let world = formatted_world();
        let capture = world.capture(true).unwrap();
        world.read_back_after_paste_takes(2, Duration::from_secs(3600));
        let started = Instant::now();
        let outcome = world.proofread(&capture, FIXED);
        assert!(
            matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Partial { applied: 1, total: 2 })),
            "{outcome:?}"
        );
        let took = started.elapsed();
        assert!(took < (CHROMIUM_PASTE_WAIT + LATE_ANSWER) * 2, "{took:?}");
        // The second change may yet show up: its fix stays on the clipboard.
        assert_eq!(world.clipboard_text().as_deref(), Some("they’re"));
    }

    #[test]
    fn a_plain_web_field_gets_one_paste_as_before() {
        let mut web = field("Rhyan said their going. Kyndal have the notes.");
        web.framework = "Chrome".into();
        let world = World::new("chrome.exe").with_field(web);
        let capture = world.capture(true).unwrap();
        let fixed = "Rhyan said they’re going. Kyndal has the notes.";
        assert!(matches!(world.proofread(&capture, fixed), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["Ctrl+V"]);
        assert!(world.selections().is_empty());
        assert_eq!(world.document(), fixed);
    }

    #[test]
    fn a_change_is_placed_in_utf16_units_of_the_document() {
        let runs = [Run { start: 0, end: 7, object: 0, offset: 3 }, Run { start: 7, end: 12, object: 1, offset: 0 }];
        let text = "👋🏽 teh, nice";
        let step = |object, start, end| Step { object, start, end, old: String::new(), new: String::new() };
        // Characters 3..6 of element 0 are characters 0..3 of the selection, "👋🏽 ".
        assert_eq!(place(text, 10, &runs, &step(0, 3, 6)), Some((10, 15)));
        assert_eq!(place(text, 10, &runs, &step(0, 6, 9)), Some((15, 18)), "\"teh\" past the emoji");
        assert_eq!(place(text, 10, &runs, &step(1, 1, 5)), Some((20, 24)), "\"nice\"");
        assert_eq!(place(text, 10, &runs, &step(0, 8, 11)), None, "past what the selection holds of it");
        assert_eq!(place(text, 10, &runs, &step(2, 0, 1)), None, "an element with no runs");
    }

    #[test]
    fn verification_reads_a_no_break_space_as_a_space_and_any_line_ending() {
        let mut field = field("teh");
        field.start = 6;
        field.before = utf16("Rhyan ");
        field.after = utf16(" notes");
        assert!(holds(&utf16("Rhyan the\u{A0}notes"), &field, "the"));
        assert!(!holds(&utf16("Rhyan teh notes"), &field, "the"));
        field.after = utf16("\r\nnext");
        assert!(holds(&utf16("Rhyan line one\nline two\nnext"), &field, "line one\r\nline two"));
        assert!(holds(&utf16("Rhyan line one\rline two\rnext"), &field, "line one\nline two"));
    }
}
