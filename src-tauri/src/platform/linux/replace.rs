//! The replace chain: puts a correction where the selection was, or says why it didn't.
//!
//! 1. Refocus the window the text came from, and wait for the desktop to confirm it's in front.
//!    Unconfirmed: copy-only. Then wait for the app to say its field has focus.
//! 2. Read the field again through AT-SPI: the same field with the same selection, or it's stale.
//!    It's read once more right before each Ctrl+V, since the user can click or type meanwhile.
//! 3. Paste, as a clipboard transaction: the user's clipboard aside, the correction in (marked
//!    sensitive), Ctrl+V to that window, the user's clipboard back unless something newer was
//!    copied. A copy the user makes before Ctrl+V stops the paste. A proofread of formatted text in
//!    a web editor is pasted change by change, each over only the words it fixes, so nothing around
//!    them is rewritten; anything else is one paste over the whole selection, with its formatting as
//!    HTML.
//! 4. Read the field back: it must hold the fix, and no longer read as it did right before Ctrl+V,
//!    since the text can pass for the fixed text before the app has pasted. Unconfirmed after a
//!    paste means the paste may have landed: uncertain, never retried, so the text is never written
//!    twice. The fix then stays on the clipboard, so a paste that lands late can't insert the user's
//!    old clipboard instead.
//!
//! Corrections are never written through AT-SPI's editable-text calls, which break undo.

use super::atspi::{Field, FieldId, Moved};
use super::capture::Services;
use super::clipboard::{ClipboardError, Limits, Restore, Transaction};
use super::desktop::{Desktop, Shortcut, WindowRef};
use super::{Capture, Source, trace};
use crate::platform::{PlatformError, ReplaceMode, ReplaceOutcome, log_lines};
use std::time::{Duration, Instant};
use supereditr_core::policy::{self, Selection};
use supereditr_core::rich::Step;

/// How long the desktop gets to bring the window back to the front.
const FOCUS_WAIT: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 600 });
/// How long the app then gets to say its field has focus again: it hears that its window is in front
/// after the desktop does.
const FIELD_WAIT: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 250 });
/// How long the app gets to hear of the new clipboard before Ctrl+V. Wayland tells the focused app
/// about a new clipboard with an event of its own: a Ctrl+V straight after it can paste the
/// clipboard before (in the smoke tests, about one paste in 75 pasted nothing that way).
const CLIPBOARD_SETTLE: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 60 });
/// The most writes a proofread applied in place takes. Each costs up to a quarter of a second, so
/// more replaces the whole selection, which is one paste.
const MAX_WRITES: usize = 4;
/// How long an editor gets to notice that its selection moved, before a paste over it. One editor
/// (Slate) handles selection changes at most once in 100 ms, and pastes at its old caret until it
/// has: in a browser, some pastes 90 ms after the selection moved went to the wrong place; none did
/// from 100 ms on, on a slowed or busy page too.
const SELECTION_SETTLE: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 120 });
/// How long a paste gets to show up in the field.
const PASTE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 1000 });

pub async fn replace(
    services: &Services<'_>,
    capture: &Capture,
    text: &str,
    proofread: bool,
    mode: ReplaceMode<'_>,
) -> ReplaceOutcome {
    let started = Instant::now();
    // While a replacement runs, the app reports its text and selection changes, so each wait for one
    // ends the moment it happens.
    let reported = capture.source == Source::Atspi && capture.editable;
    if reported {
        services.fields.report_changes(true).await;
    }
    let outcome = attempt(services, capture, text, proofread, mode).await;
    if reported {
        services.fields.report_changes(false).await;
    }
    trace(format_args!(
        "{}",
        log_lines::Replaced { app: &capture.bundle_id, anyway: false, outcome: &outcome, took: started.elapsed() }
    ));
    outcome
}

async fn attempt(
    services: &Services<'_>,
    capture: &Capture,
    text: &str,
    proofread: bool,
    mode: ReplaceMode<'_>,
) -> ReplaceOutcome {
    let copy_only = || ReplaceOutcome::CopyOnly(PlatformError::CopyOnly);
    let unchecked_selection = |error| {
        if mode.is_quick_fix() { ReplaceOutcome::FocusMoved } else { mode.refusal(error) }
    };
    if let Err(error) = mode.check() {
        return mode.refusal(error);
    }
    let (Some(window), Some(field)) = (&capture.window, &capture.field) else { return copy_only() };
    if capture.source != Source::Atspi || !capture.editable {
        return copy_only();
    }
    let capabilities = services.desktop.capabilities(window).await;
    if !capabilities.send_keys || (!mode.is_quick_fix() && !capabilities.focus) {
        return copy_only();
    }
    if mode.is_quick_fix() && !in_front(services.desktop, window) {
        return ReplaceOutcome::FocusMoved;
    }
    if !mode.is_quick_fix() && !bring_back(services.desktop, window).await {
        trace(format_args!("replace {}: the window didn’t come back to the front", capture.bundle_id));
        return copy_only();
    }
    if !mode.is_quick_fix() {
        wait_for_field(services, field).await;
    }
    if let Err(error) = check_selection(services, window, field).await {
        return unchecked_selection(error);
    }
    // The field holds the fix already. A paste would change nothing, so nothing could confirm it.
    if unix_lines(text) == unix_lines(&field.selected) {
        return ReplaceOutcome::Applied;
    }
    let mut transaction = match Transaction::begin(services.clipboard, &Limits::default()) {
        Ok(transaction) => transaction,
        Err(error @ ClipboardError::CantKeep(_)) => return clipboard_kept(&error),
        Err(_) => return copy_only(),
    };
    // Formatting the app reported goes back with the text: a web editor makes plain paragraphs of
    // plain text, so a heading, a list, a code block, bold or a link would be lost. An editor that
    // pastes plain text ignores the HTML, and a field without formatting gets none.
    let formatting = field.rich.as_ref().filter(|rich| field.embedded && rich.formatted(&capture.text));
    let html = formatting.and_then(|rich| supereditr_core::rich::html(&capture.text, rich, text));
    let steps = formatting.and_then(|_| steps(capture, field, text, proofread));
    if let Some((steps, changes)) = &steps {
        match in_place(services, capture, window, field, (steps, *changes), &mut transaction, mode).await {
            InPlace::Untouched => {}
            InPlace::Stopped(outcome) => return refuse(transaction, outcome),
            InPlace::Unlanded(outcome) => {
                // The paste may still land late. Leave the fix on the clipboard rather than
                // restoring, so a late paste can't insert the user's old clipboard instead.
                transaction.leave();
                return outcome;
            }
            InPlace::Done => {
                // Each change was seen to land; this checks that the text around them is right too.
                let landed = landed(services, field, text, None).await;
                match transaction.restore() {
                    Restore::Restored => {}
                    other => trace(format_args!("paste {}: clipboard {other:?}", capture.bundle_id)),
                }
                return match landed {
                    true => ReplaceOutcome::Applied,
                    false => ReplaceOutcome::Uncertain(PlatformError::Unverified),
                };
            }
        }
    }
    if formatting.is_some() {
        trace(format_args!("{}", log_lines::PastedFormatting { app: &capture.bundle_id, html: html.is_some() }));
    }
    if mode.is_quick_fix()
        && let Err(error) = check_selection(services, window, field).await
    {
        return refuse(transaction, unchecked_selection(error));
    }
    if let Err(error) = mode.check() {
        return refuse(transaction, mode.refusal(error));
    }
    match transaction.put_text(text, html.as_deref()) {
        Ok(()) => {}
        Err(error @ ClipboardError::CantKeep(_)) => return clipboard_kept(&error),
        Err(_) => return refuse(transaction, copy_only()),
    }
    super::wait_for_shortcut_release();
    tokio::time::sleep(CLIPBOARD_SETTLE).await;
    let before = reading(services, field, text).await;
    // The last looks before Ctrl+V: at the field, which can take a while to read, then at the
    // clipboard, which can't.
    if let Err(error) = check_selection(services, window, field).await {
        return refuse(transaction, unchecked_selection(error));
    }
    if let Err(error) = mode.check() {
        return refuse(transaction, mode.refusal(error));
    }
    if !transaction.owned() {
        return refuse(transaction, newer_copy());
    }
    if services.desktop.send_shortcut(window, Shortcut::ctrl("V")).await.is_err() {
        return refuse(transaction, ReplaceOutcome::CopyOnly(PlatformError::ReplaceFailed));
    }
    // A field that couldn't be read before the paste can't confirm it: its text may have passed for
    // the fix all along.
    let landed = match &before {
        Some(before) => landed(services, field, text, Some(before)).await,
        None => false,
    };
    if !landed {
        // The paste may still land late. Leave the suggestion on the clipboard rather than
        // restoring, so a late paste can't insert the user's old clipboard instead.
        transaction.leave();
        return ReplaceOutcome::Uncertain(PlatformError::Unverified);
    }
    match transaction.restore() {
        Restore::Restored => {}
        other => trace(format_args!("replace {}: clipboard {other:?}", capture.bundle_id)),
    }
    ReplaceOutcome::Applied
}

/// Ends a replacement that pasted nothing and gives the user's clipboard back. A copy-only outcome
/// puts the suggestion on the clipboard, which would lose what the user copied meanwhile: then the
/// suggestion stays on screen instead.
fn refuse(mut transaction: Transaction<'_>, outcome: ReplaceOutcome) -> ReplaceOutcome {
    // Only a copy-only outcome needs to know, and finding out can take several reads.
    let newer = matches!(outcome, ReplaceOutcome::CopyOnly(_)) && transaction.copied_meanwhile();
    transaction.restore();
    match outcome {
        ReplaceOutcome::CopyOnly(_) if newer => newer_copy(),
        outcome => outcome,
    }
}

fn newer_copy() -> ReplaceOutcome {
    clipboard_kept(&"You copied something just now, so SuperEditr didn’t paste and left your copy on the clipboard")
}

fn clipboard_kept(why: &dyn std::fmt::Display) -> ReplaceOutcome {
    ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(format!("{why}. Copy the suggestion from here.")))
}

/// Whether `now` is the captured field with the captured selection. A web editor's offsets count a
/// whole paragraph as one character, so where the selection is inside each one is compared too.
fn unchanged(field: &Field, now: &Field) -> bool {
    policy::selection_unchanged(
        now.id == field.id && (now.start, now.end) == (field.start, field.end) && now.runs == field.runs,
        Selection::text(field.selected.as_str()),
        Selection::text(now.selected.as_str()),
    )
}

/// AT-SPI reports the focused field, selected text and offsets, without surrounding text.
async fn check_selection(services: &Services<'_>, window: &WindowRef, field: &Field) -> Result<(), PlatformError> {
    let now = services.fields.focused(window.pid).await.map_err(|_| PlatformError::CopyOnly)?;
    // A long selection takes a while to read, and focus can move meanwhile.
    let same = now.is_some_and(|now| unchanged(field, &now)) && services.fields.has_focus(&field.id).await;
    if !in_front(services.desktop, window) {
        return Err(PlatformError::FocusNotReturned);
    }
    if !same {
        return Err(PlatformError::Stale);
    }
    Ok(())
}

/// The writes that apply `text` in place, and how many changes they make, when it is a proofread
/// of a few local changes that lie in text the read placed and take at most [`MAX_WRITES`] writes.
/// None says to replace the whole selection.
fn steps(capture: &Capture, field: &Field, text: &str, proofread: bool) -> Option<(Vec<Step>, usize)> {
    let whole = |why: &dyn std::fmt::Display| {
        trace(format_args!("{}", log_lines::PastedWhole { app: &capture.bundle_id, why }));
        None
    };
    let edits = match supereditr_core::edits::plan(&capture.text, text, proofread, &capture.protected()) {
        Ok(edits) if edits.is_empty() => return None,
        Ok(edits) => edits,
        Err(why) => return whole(&why),
    };
    let root = field.rich.as_ref()?;
    match supereditr_core::rich::steps(&capture.text, root, &field.runs, &edits) {
        Some(steps) if steps.iter().any(|step| step.object >= field.objects.len()) => {
            whole(&"a change isn’t inside one element’s text")
        }
        Some(steps) if steps.len() > MAX_WRITES => {
            whole(&log_lines::TooManyWrites { changes: edits.len(), writes: steps.len(), max: MAX_WRITES })
        }
        Some(steps) => Some((steps, edits.len())),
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
    /// A change was pasted but didn't show up in time: the paste may still land late.
    Unlanded(ReplaceOutcome),
}

/// Applies a proofread as `steps`, last first: each selects the words it changes in the element
/// that holds them, reads them back, pastes over them and reads the result back. Once a step is
/// written there is no going back: a later failure stops and reports a partial fix.
async fn in_place(
    services: &Services<'_>,
    capture: &Capture,
    window: &WindowRef,
    field: &Field,
    plan: (&[Step], usize),
    transaction: &mut Transaction<'_>,
    mode: ReplaceMode<'_>,
) -> InPlace {
    let (steps, changes) = plan;
    let started = Instant::now();
    let untouched = |why: &str| {
        trace(format_args!("{}", log_lines::PastedWhole { app: &capture.bundle_id, why: &why }));
        InPlace::Untouched
    };
    let range = |step: &Step| (step.start as i32, step.end as i32);
    // Every place is checked before anything is written.
    for step in steps {
        let (start, end) = range(step);
        let there = services.fields.text(&field.objects[step.object], start, end).await;
        if there.ok().as_deref() != Some(step.old.as_str()) {
            return untouched("the field’s text doesn’t line up with the changes");
        }
    }
    for (i, step) in steps.iter().enumerate() {
        let stopped = |why: &str| {
            trace(format_args!(
                "paste {}: applied in place partly: {i} of {} edits, then {why}",
                capture.bundle_id,
                steps.len()
            ));
            // With nothing applied, the first edit may still have landed unseen.
            ReplaceOutcome::Uncertain(match i {
                0 => PlatformError::Unverified,
                applied => PlatformError::Partial { applied, total: steps.len() },
            })
        };
        let cancelled = || match i {
            0 => ReplaceOutcome::Cancelled,
            _ => stopped("the quick fix ended"),
        };
        let id = &field.objects[step.object];
        let (start, end) = range(step);
        let focused = in_front(services.desktop, window) && services.fields.has_focus(&field.id).await;
        if !focused && i == 0 && mode.is_quick_fix() {
            return InPlace::Stopped(ReplaceOutcome::FocusMoved);
        }
        if mode.check().is_err() {
            return InPlace::Stopped(cancelled());
        }
        let moved = match focused {
            true => services.fields.select(id, start, end).await.unwrap_or(Moved::Unconfirmed),
            false => Moved::Refused,
        };
        if moved != Moved::Yes {
            if i > 0 {
                return InPlace::Stopped(stopped("the words to fix couldn’t be selected"));
            }
            // Nothing is written yet. An app that refused still has the selection as captured, and
            // all of it can be replaced, as long as it still holds the captured text. One that
            // didn't answer in time may move its selection yet, so nothing more is written.
            let kept = moved == Moved::Refused
                && services.fields.focused(window.pid).await.ok().flatten().is_some_and(|now| unchanged(field, &now));
            return match kept {
                true => untouched("the app doesn’t let SuperEditr move the selection"),
                false => {
                    trace(format_args!("paste {}: nothing written: the selection may have moved", capture.bundle_id));
                    InPlace::Stopped(mode.refusal(PlatformError::Stale))
                }
            };
        }
        // An editor can take a moment to notice its selection moved (one waits up to 100 ms), and
        // until then pastes where it had it. So the selection gets time to settle, and must still
        // be on the words right before the paste.
        if i == 0 {
            super::wait_for_shortcut_release();
        }
        if mode.check().is_err() {
            return InPlace::Stopped(cancelled());
        }
        match transaction.put_text(&step.new, None) {
            Ok(()) => {}
            Err(error @ ClipboardError::CantKeep(_)) if i == 0 => return InPlace::Stopped(clipboard_kept(&error)),
            Err(_) => return InPlace::Stopped(stopped("the clipboard didn’t take the fix")),
        }
        tokio::time::sleep(SELECTION_SETTLE).await;
        let before = stretch(services, id, start, &step.new).await;
        // A field can keep its selection without having focus, and Ctrl+V goes to whichever has it.
        if before.is_none()
            || !services.fields.selected(id, start, end).await
            || !services.fields.has_focus(&field.id).await
            || !in_front(services.desktop, window)
        {
            // The first paste never goes over anything but the words; later ones can't be undone
            // by replacing everything, so they stop too.
            return match i {
                0 => {
                    trace(format_args!("paste {}: nothing written: the selection moved again", capture.bundle_id));
                    InPlace::Stopped(mode.refusal(PlatformError::Stale))
                }
                _ => InPlace::Stopped(stopped("the selection moved off the words to fix")),
            };
        }
        if mode.check().is_err() {
            return InPlace::Stopped(cancelled());
        }
        if !transaction.owned() {
            return InPlace::Stopped(match i {
                0 => newer_copy(),
                _ => stopped("something else was copied"),
            });
        }
        if services.desktop.send_shortcut(window, Shortcut::ctrl("V")).await.is_err() {
            return InPlace::Stopped(stopped("the paste couldn’t be sent"));
        }
        let pasted = Instant::now();
        loop {
            let now = stretch(services, id, start, &step.new).await;
            if now != before && now.is_some_and(|(text, _)| text == step.new) {
                break;
            }
            if pasted.elapsed() >= PASTE_WAIT {
                return InPlace::Unlanded(stopped("a change didn’t land"));
            }
            services.fields.changed(Duration::from_millis(20)).await;
        }
    }
    // The caret after the fixed text, where replacing the whole selection leaves it.
    if let Some((object, end)) = supereditr_core::rich::end_after(&field.runs, steps)
        && let Some(id) = field.objects.get(object)
        && in_front(services.desktop, window)
        && mode.check().is_ok()
    {
        let _ = services.fields.select(id, end as i32, end as i32).await;
    }
    trace(format_args!(
        "{}",
        log_lines::PastedInPlace {
            app: &capture.bundle_id,
            changes,
            writes: steps.len(),
            ms: started.elapsed().as_millis(),
        }
    ));
    InPlace::Done
}

/// Focuses `window` if it isn't in front, and waits until the desktop says it is.
async fn bring_back(desktop: &dyn Desktop, window: &WindowRef) -> bool {
    if in_front(desktop, window) {
        return true;
    }
    if desktop.focus(window).await.is_err() {
        return false;
    }
    let started = Instant::now();
    while started.elapsed() < FOCUS_WAIT {
        if in_front(desktop, window) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    false
}

/// Waits until the app says `field` has focus. One that never does is left to `check_selection`,
/// which writes nothing then.
async fn wait_for_field(services: &Services<'_>, field: &Field) {
    let started = Instant::now();
    while !services.fields.has_focus(&field.id).await && started.elapsed() < FIELD_WAIT {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn in_front(desktop: &dyn Desktop, window: &WindowRef) -> bool {
    desktop.front_window().is_ok_and(|front| front.handle == window.handle && front.pid == window.pid)
}

/// The text a paste is checked in, and the length of the text it is part of.
type Reading = (String, i32);

/// As many characters of an object's text as `new` has, from `start`, and how many the object has.
/// The same characters can be there before `new` is pasted (the "you" of "you you"), but not in a
/// text of the same length, unless `new` is what it replaces. So the two together show whether a
/// paste landed, without reading the rest of a long text. Nothing past the end is asked for, which
/// an app may refuse: `new` can be longer than what is left of the text before it is pasted.
async fn stretch(services: &Services<'_>, id: &FieldId, start: i32, new: &str) -> Option<Reading> {
    let length = services.fields.length(id).await.ok()?;
    let end = (start + new.chars().count() as i32).min(length);
    let text = if start < end { services.fields.text(id, start, end).await.ok()? } else { String::new() };
    Some((text, length))
}

/// What a paste of `text` over the selection is checked in: where the selection began, or in a
/// field of embedded objects, all of its text.
async fn reading(services: &Services<'_>, field: &Field, text: &str) -> Option<Reading> {
    if !field.embedded {
        return stretch(services, &field.id, field.start, &unix_lines(text)).await;
    }
    let whole = services.fields.whole_text(field).await.ok()?;
    let length = whole.chars().count() as i32;
    Some((whole, length))
}

/// Whether the field now holds `text` where the selection began, and no longer reads as it did
/// `before` the paste, when given. In a field of embedded objects (a web editor's paragraphs),
/// offsets move when a paste adds or removes paragraphs, and an editor may turn an empty line into
/// none: there, the field's words must hold the text's words.
async fn landed(services: &Services<'_>, field: &Field, text: &str, before: Option<&Reading>) -> bool {
    let wanted = unix_lines(text);
    let holds = |now: &str| match field.embedded {
        true => words(now).contains(&words(&wanted)),
        false => unix_lines(now) == wanted,
    };
    let started = Instant::now();
    loop {
        let now = reading(services, field, text).await;
        if now.is_some_and(|now| Some(&now) != before && holds(&now.0)) {
            return true;
        }
        if started.elapsed() >= PASTE_WAIT {
            return false;
        }
        services.fields.changed(Duration::from_millis(20)).await;
    }
}

fn unix_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// `text`'s words, one space apart, without the zero-width characters editors put around code.
pub(super) fn words(text: &str) -> String {
    let visible: String = text.chars().filter(|c| !matches!(c, '\u{200B}' | '\u{2060}' | '\u{FEFF}')).collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    fn captured(world: &World) -> Capture {
        world.capture(true, false).unwrap()
    }

    #[test]
    fn a_paste_that_lands_is_applied_and_the_clipboard_comes_back() {
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["CTRL V"]);
        assert_eq!(world.field_text(), "They’re going too the store tomorow.");
        assert_eq!(world.clipboard.get("text/plain;charset=utf-8").unwrap(), b"Rhyan's own copy");
        assert!(world.clipboard.types().contains(&"text/html".to_string()));
    }

    #[test]
    fn the_window_is_brought_back_before_anything_is_written() {
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.put_panel_in_front();
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.focus_requests(), 1);
    }

    #[test]
    fn a_field_that_gets_its_focus_back_late_is_waited_for() {
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting().focusing_late(3);
        let capture = captured(&world);
        world.put_panel_in_front();
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.field_text(), "They’re going too the store tomorow.");
    }

    #[test]
    fn a_field_that_never_gets_its_focus_back_gets_nothing() {
        let world =
            World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting().focusing_late(usize::MAX);
        let capture = captured(&world);
        world.put_panel_in_front();
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
    }

    #[test]
    fn a_window_that_doesnt_come_back_is_copy_only_and_nothing_is_written() {
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting().refusing_focus();
        let capture = captured(&world);
        world.put_panel_in_front();
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::CopyOnly(PlatformError::CopyOnly)));
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_offers(), 0);
    }

    #[test]
    fn quick_fix_keeps_focus_and_clipboard_after_the_user_switches_windows() {
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.put_panel_in_front();
        assert!(matches!(world.quick_fix(&capture, "They’re going"), ReplaceOutcome::FocusMoved));
        assert_eq!(world.focus_requests(), 0);
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_offers(), 0);
        assert!(world.field_text().starts_with("Their going"));
        assert_eq!(world.clipboard.get("text/plain;charset=utf-8").unwrap(), b"Rhyan's own copy");
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.focus_requests(), 1);
    }

    #[test]
    fn quick_fix_writes_in_the_focused_window_without_requesting_focus() {
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        assert!(matches!(world.quick_fix(&capture, "They’re going"), ReplaceOutcome::Applied));
        assert_eq!(world.focus_requests(), 0);
        assert!(world.field_text().starts_with("They’re going"));
    }

    #[test]
    fn a_clipboard_too_big_to_put_aside_is_kept_and_nothing_is_pasted() {
        use super::super::clipboard::DataControl;
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        let image = vec![7u8; (16 << 20) + 1];
        world.clipboard.offer(vec![("image/png".into(), image.clone())]).unwrap();
        world.clear_keys();
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_))), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard.get("image/png").unwrap(), image);
    }

    #[test]
    fn a_changed_selection_is_stale() {
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.select(0, 5);
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::CopyOnly(PlatformError::Stale)));
        assert!(world.keys_sent().is_empty());
    }

    #[test]
    fn a_paste_that_cant_be_confirmed_is_uncertain_and_not_tried_again() {
        // Ctrl+V reaches the window, but the field never shows the new text.
        let world = World::new("org.gnome.TextEditor").with_field(field("Their going"));
        let capture = captured(&world);
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)));
        assert_eq!(world.keys_sent(), ["CTRL V"], "one paste, never a second");
        assert_eq!(
            world.clipboard.get("text/plain;charset=utf-8").unwrap(),
            "They’re going".as_bytes(),
            "a late Ctrl+V must paste the suggestion, not the user's old clipboard"
        );
    }

    #[test]
    fn a_change_pasted_in_place_that_cant_be_confirmed_stays_on_the_clipboard() {
        // The app takes the selection, but the field never shows the pasted words.
        let world = World::new("chromium").with_field(formatted("Their going realy soon", "npm ci"));
        let capture = captured(&world);
        let fixed = "They’re going really soon\nnpm ci";
        let outcome = world.proofread(&capture, fixed);
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["CTRL V"], "one paste, never a second");
        let held = String::from_utf8(world.clipboard.get("text/plain;charset=utf-8").unwrap()).unwrap();
        assert!(held != "Rhyan's own copy" && fixed.contains(&held), "the change stays on the clipboard: {held}");
    }

    #[test]
    fn a_paste_into_a_web_editors_paragraphs_is_checked_by_its_words() {
        let mut paragraphs = field("Their going\n\nSee you soon.");
        paragraphs.embedded = true;
        let world = World::new("chromium").with_field(paragraphs).pasting();
        let capture = captured(&world);
        assert!(matches!(world.replace(&capture, "They’re going\n\nSee you soon."), ReplaceOutcome::Applied));
    }

    #[test]
    fn formatting_in_a_web_editor_is_pasted_as_html_too() {
        use supereditr_core::rich::{Object, Piece, assemble};
        let block = |tag: &str, run: &str| {
            Piece::Object(Object {
                tag: tag.into(),
                block: true,
                pieces: vec![Piece::Text(run.into())],
                ..Object::default()
            })
        };
        let read =
            assemble(&[block("h2", "Their going"), block("pre", "npm ci\nnpm test"), block("p", "See you soon.")]);
        let mut editor = field(&read.text);
        editor.embedded = true;
        editor.code = read.root.code();
        editor.rich = Some(read.root);
        let world = World::new("chromium").with_field(editor).pasting();
        let capture = captured(&world);
        let fixed = "They’re going\nnpm ci\nnpm test\nSee you soon.";
        assert!(matches!(world.replace(&capture, fixed), ReplaceOutcome::Applied));
        assert_eq!(
            world.pasted_html().as_deref(),
            Some(
                "<meta charset=\"utf-8\"><h2>They’re going</h2><pre><code>npm ci\nnpm test</code></pre><p>See you soon.</p>"
            )
        );
        assert!(world.field_text().starts_with(fixed), "the plain text is the fix as it is");
        assert_eq!(world.clipboard.get("text/html").unwrap(), b"<b>Rhyan's</b> own copy", "the user's HTML is back");
    }

    /// A heading and a code block in a web editor, as read: the fake app holds all of its text in
    /// one element, so each run is where it is in the text.
    fn formatted(heading: &str, code: &str) -> super::super::atspi::Field {
        use supereditr_core::rich::{Object, Piece, assemble};
        let block = |tag: &str, run: &str, offset: usize| {
            let pieces = vec![Piece::Run { text: run.into(), object: 0, offset }];
            Piece::Object(Object { tag: tag.into(), block: true, pieces, ..Object::default() })
        };
        let read = assemble(&[block("h2", heading, 0), block("pre", code, heading.chars().count() + 1)]);
        let mut editor = field(&read.text);
        editor.embedded = true;
        editor.code = read.root.code();
        editor.rich = Some(read.root);
        editor.runs = read.runs;
        editor.objects = vec![editor.id.clone()];
        editor
    }

    #[test]
    fn a_proofread_of_formatted_text_is_pasted_change_by_change() {
        let world = World::new("chromium").with_field(formatted("Their going realy soon", "npm ci")).pasting();
        let capture = captured(&world);
        let fixed = "They’re going really soon\nnpm ci";
        assert!(matches!(world.proofread(&capture, fixed), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["CTRL V"], "one paste for the stretch that holds both changes");
        assert_eq!(world.pasted_html(), None, "only the changed words are pasted, as plain text");
        assert!(world.field_text().starts_with(fixed), "{}", world.field_text());
        assert_eq!(world.clipboard.get("text/plain;charset=utf-8").unwrap(), b"Rhyan's own copy");
    }

    #[test]
    fn more_than_four_writes_replace_the_whole_selection_in_one_paste() {
        // A heading and five paragraphs, each with a typo: five writes.
        let editor = paragraphs(&["Notes", "teh one", "teh two", "teh three", "teh four", "teh five"]);
        let fixed = editor.selected.replace("teh", "the");
        let world = World::new("chromium").with_field(editor).pasting();
        let capture = captured(&world);
        assert!(matches!(world.proofread(&capture, &fixed), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["CTRL V"], "one paste of everything");
        assert!(world.pasted_html().is_some_and(|html| html.contains("<h2>Notes</h2><p>the one</p>")));

        // Fewer are written in place, and apps report their changes only while it runs.
        let world = World::new("chromium").with_field(formatted("Their going realy soon", "npm ci")).pasting();
        let capture = captured(&world);
        assert!(matches!(world.proofread(&capture, "They’re going really soon\nnpm ci"), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["CTRL V"], "two changes in one stretch of text are one write");
        assert_eq!(world.change_reports(), [true, false], "apps report changes only while it runs");
    }

    #[test]
    fn a_rewrite_or_an_app_that_keeps_its_selection_gets_the_whole_selection() {
        let fixed = "They’re going really soon\nnpm ci";
        let world = World::new("chromium").with_field(formatted("Their going realy soon", "npm ci")).pasting();
        let capture = captured(&world);
        assert!(matches!(world.replace(&capture, fixed), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["CTRL V"]);
        assert!(world.pasted_html().is_some_and(|html| html.contains("<h2>They’re going really soon</h2>")));

        let world = World::new("chromium")
            .with_field(formatted("Their going realy soon", "npm ci"))
            .pasting()
            .answering_a_selection(Moved::Refused);
        let capture = captured(&world);
        assert!(matches!(world.proofread(&capture, fixed), ReplaceOutcome::Applied));
        assert_eq!(world.keys_sent(), ["CTRL V"], "one paste of everything");
        assert!(world.field_text().starts_with(fixed), "{}", world.field_text());
    }

    #[test]
    fn a_selection_edited_before_the_app_refuses_is_never_pasted_over() {
        // The app refuses to move its selection, and the selected text changed in the same place
        // since it was last checked: the fix was made for other words, so nothing is pasted.
        let world = World::new("chromium")
            .with_field(formatted("Their going realy soon", "npm ci"))
            .pasting()
            .answering_a_selection(Moved::Refused)
            .edited_when_asked_to_select("Kyndal is going very soon\nnpm ci");
        let capture = captured(&world);
        let outcome = world.proofread(&capture, "They’re going really soon\nnpm ci");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
    }

    #[test]
    fn a_selection_that_may_still_move_is_never_pasted_over() {
        // The app took the request to select the first words but hasn't shown it in time: the
        // selection may move at any moment, so neither the words nor the whole text is pasted.
        let world = World::new("chromium")
            .with_field(formatted("Their going realy soon", "npm ci"))
            .pasting()
            .answering_a_selection(Moved::Unconfirmed);
        let capture = captured(&world);
        let outcome = world.proofread(&capture, "They’re going really soon\nnpm ci");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert!(world.field_text().starts_with("Their going realy soon"));
        assert_eq!(world.clipboard.get("text/plain;charset=utf-8").unwrap(), b"Rhyan's own copy");
    }

    #[test]
    fn a_selection_that_moves_off_the_words_isnt_pasted_over() {
        let world = World::new("chromium")
            .with_field(formatted("Their going realy soon", "npm ci"))
            .pasting()
            .moving_its_selection_back();
        let capture = captured(&world);
        let outcome = world.proofread(&capture, "They’re going really soon\nnpm ci");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert!(world.field_text().starts_with("Their going realy soon"));
    }

    #[test]
    fn a_field_without_formatting_gets_plain_text_only() {
        use supereditr_core::rich::{Object, Piece, assemble};
        let paragraph = |run: &str| {
            Piece::Object(Object {
                tag: "p".into(),
                block: true,
                pieces: vec![Piece::Text(run.into())],
                ..Object::default()
            })
        };
        let read = assemble(&[paragraph("Their going"), paragraph("\n"), paragraph("See you soon.")]);
        let mut paragraphs = field(&read.text);
        paragraphs.embedded = true;
        paragraphs.rich = Some(read.root);
        let world = World::new("chromium").with_field(paragraphs).pasting();
        let capture = captured(&world);
        assert!(matches!(world.replace(&capture, "They’re going\n\nSee you soon."), ReplaceOutcome::Applied));
        assert_eq!(world.pasted_html(), None);
    }

    #[test]
    fn words_ignore_line_breaks_and_the_spaces_around_code() {
        assert_eq!(words("\u{200B}teh fix\u{200B} first.\n\nSee  you"), "teh fix first. See you");
    }

    #[test]
    fn copy_only_captures_are_never_pasted() {
        let world = World::new("foot").copying("make deploy");
        let capture = captured(&world);
        world.clear_keys();
        assert!(matches!(
            world.replace(&capture, "make deploy-all"),
            ReplaceOutcome::CopyOnly(PlatformError::CopyOnly)
        ));
        assert!(world.keys_sent().is_empty());
    }

    /// Paragraphs of a web editor with their formatting, as read: like [`formatted`], each is where
    /// it is in the text. The first is a heading.
    fn paragraphs(lines: &[&str]) -> Field {
        use supereditr_core::rich::{Object, Piece, assemble};
        let mut offset = 0;
        let pieces: Vec<Piece> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let pieces = vec![Piece::Run { text: (*line).into(), object: 0, offset }];
                offset += line.chars().count() + 1;
                Piece::Object(Object {
                    tag: if i == 0 { "h2" } else { "p" }.into(),
                    block: true,
                    pieces,
                    ..Object::default()
                })
            })
            .collect();
        let read = assemble(&pieces);
        let mut editor = field(&read.text);
        editor.embedded = true;
        editor.rich = Some(read.root);
        editor.runs = read.runs;
        editor.objects = vec![editor.id.clone()];
        editor
    }

    /// Two changes far enough apart to be two writes, the last one first.
    const TWO_WRITES: (&[&str], &str) = (&["Notes", "teh one", "teh two"], "Notes\nthe one\nthe two");

    fn clipboard_was_kept(outcome: &ReplaceOutcome) -> bool {
        matches!(outcome, ReplaceOutcome::ClipboardKept(PlatformError::ClipboardNotKept(_)))
    }

    #[test]
    fn a_copy_made_before_the_fix_is_on_the_clipboard_comes_back() {
        // The user copies right after both types of the old clipboard were put aside.
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Read, 2, |clipboard, _| clipboard.copy_from_app("Kyndal's newer copy"));
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert!(world.field_text().starts_with("They’re going"));
        assert_eq!(world.copied(), "Kyndal's newer copy");
    }

    #[test]
    fn a_copy_made_between_two_changes_comes_back() {
        let (lines, fixed) = TWO_WRITES;
        let world = World::new("chromium").with_field(paragraphs(lines)).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Pasted, 1, |clipboard, _| clipboard.copy_from_app("Kyndal's newer copy"));
        let outcome = world.proofread(&capture, fixed);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["CTRL V", "CTRL V"]);
        assert!(world.field_text().starts_with(fixed), "{}", world.field_text());
        assert_eq!(world.copied(), "Kyndal's newer copy");
    }

    #[test]
    fn a_copy_made_after_the_fix_is_on_the_clipboard_is_kept_and_never_pasted() {
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Written, 1, |clipboard, _| clipboard.copy_from_app("Kyndal's newer copy"));
        let outcome = world.replace(&capture, "They’re going");
        assert!(clipboard_was_kept(&outcome), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.field_text(), "Their going too the store tomorow.");
        assert_eq!(world.copied(), "Kyndal's newer copy");
    }

    #[test]
    fn a_copy_made_after_a_change_is_on_the_clipboard_is_kept_and_never_pasted() {
        let (lines, fixed) = TWO_WRITES;
        // Before the first paste, nothing is written.
        let world = World::new("chromium").with_field(paragraphs(lines)).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Written, 1, |clipboard, _| clipboard.copy_from_app("Kyndal's newer copy"));
        let outcome = world.proofread(&capture, fixed);
        assert!(clipboard_was_kept(&outcome), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.copied(), "Kyndal's newer copy");

        // Before the second, one change is.
        let world = World::new("chromium").with_field(paragraphs(lines)).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Written, 2, |clipboard, _| clipboard.copy_from_app("Kyndal's newer copy"));
        let outcome = world.proofread(&capture, fixed);
        let partial = PlatformError::Partial { applied: 1, total: 2 }.to_string();
        assert!(matches!(&outcome, ReplaceOutcome::Uncertain(why) if why.to_string() == partial), "{outcome:?}");
        assert!(world.field_text().starts_with("Notes\nteh one\nthe two"), "{}", world.field_text());
        assert_eq!(world.copied(), "Kyndal's newer copy");
    }

    #[test]
    fn a_refused_fix_never_takes_the_clipboard_from_a_newer_copy() {
        // The user copies, then clicks into another field. Copy-only would put the fix on the
        // clipboard, over that copy.
        for moment in [Moment::Read, Moment::Written] {
            let nth = if moment == Moment::Read { 2 } else { 1 };
            let world = World::new("gedit").with_field(field("Their going")).pasting();
            let capture = captured(&world);
            world.user_acts(moment, nth, |clipboard, fields| {
                clipboard.copy_from_app("Kyndal's newer copy");
                fields.focus_elsewhere();
            });
            let outcome = world.replace(&capture, "They’re going");
            assert!(clipboard_was_kept(&outcome), "{moment:?}: {outcome:?}");
            assert_eq!(world.text_elsewhere().as_deref(), Some(""));
            assert_eq!(world.copied(), "Kyndal's newer copy");
        }
    }

    #[test]
    fn a_fix_accepted_in_the_panel_isnt_pasted_once_the_selection_moved() {
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Written, 1, |_, fields| fields.move_selection(16, 21));
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.field_text(), "Their going too the store tomorow.");
        assert_eq!(world.copied(), "Rhyan's own copy");
    }

    #[test]
    fn a_fix_accepted_in_the_panel_isnt_pasted_into_another_field() {
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Written, 1, |_, fields| fields.focus_elsewhere());
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert_eq!(world.text_elsewhere().as_deref(), Some(""));
        assert_eq!(world.copied(), "Rhyan's own copy");
    }

    #[test]
    fn focus_that_moves_while_the_field_is_read_is_noticed() {
        // The last read before Ctrl+V still finds the field as captured.
        let world = World::new("gedit").with_field(field("Their going")).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::FieldRead, 2, |_, fields| fields.focus_elsewhere());
        let outcome = world.replace(&capture, "They’re going");
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert_eq!(world.text_elsewhere().as_deref(), Some(""));
    }

    #[test]
    fn the_same_words_selected_elsewhere_in_a_paragraph_are_another_selection() {
        // A web editor counts the paragraph as one character, so the field's own offsets stay.
        let there = paragraphs(&["teh one and teh one"]);
        let mut moved = there.clone();
        moved.runs[0].offset += 12;
        assert!(unchanged(&there, &there.clone()));
        assert!(!unchanged(&there, &moved));
    }

    #[test]
    fn a_change_isnt_pasted_into_another_field() {
        // The field the words were selected in keeps its selection, without focus.
        let (lines, fixed) = TWO_WRITES;
        let world = World::new("chromium").with_field(paragraphs(lines)).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Written, 1, |_, fields| fields.focus_elsewhere());
        let outcome = world.proofread(&capture, fixed);
        assert!(matches!(outcome, ReplaceOutcome::CopyOnly(PlatformError::Stale)), "{outcome:?}");
        assert_eq!(world.text_elsewhere().as_deref(), Some(""));

        // Focus moves once the first change is pasted: the second stays unwritten.
        let world = World::new("chromium").with_field(paragraphs(lines)).pasting();
        let capture = captured(&world);
        world.user_acts(Moment::Pasted, 1, |_, fields| fields.focus_elsewhere());
        let outcome = world.proofread(&capture, fixed);
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Partial { .. })), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["CTRL V"]);
        assert_eq!(world.text_elsewhere().as_deref(), Some(""));
        assert_eq!(world.copied(), "Rhyan's own copy");
    }

    #[test]
    fn text_that_already_passes_for_the_fix_doesnt_confirm_a_paste() {
        // The app gets Ctrl+V and never acts on it. A plain field starts with the fix already, and
        // a web editor holds its words elsewhere ("the store").
        let mut editor = field("teh");
        editor.embedded = true;
        for (selected, fixed) in [(field("Thanks!!"), "Thanks!"), (field("you you"), "you"), (editor, "the")] {
            let world = World::new("chromium").with_field(selected);
            let capture = captured(&world);
            let outcome = world.replace(&capture, fixed);
            assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{fixed}: {outcome:?}");
            assert_eq!(world.keys_sent(), ["CTRL V"]);
            assert_eq!(world.copied(), fixed, "a late Ctrl+V must paste the fix");
        }
    }

    #[test]
    fn text_that_already_passes_for_a_change_doesnt_confirm_its_paste() {
        let world = World::new("chromium").with_field(formatted("you you are here", "npm ci"));
        let capture = captured(&world);
        let outcome = world.proofread(&capture, "you are here\nnpm ci");
        assert!(matches!(outcome, ReplaceOutcome::Uncertain(PlatformError::Unverified)), "{outcome:?}");
        assert_eq!(world.keys_sent(), ["CTRL V"]);
        assert_ne!(world.copied(), "Rhyan's own copy", "a late Ctrl+V must paste the change");
    }

    #[test]
    fn a_paste_that_takes_a_moment_is_waited_for() {
        let mut editor = field("teh");
        editor.embedded = true;
        for (selected, fixed) in [(field("Thanks!!"), "Thanks!"), (field("you you"), "you"), (editor, "the")] {
            let world = World::new("chromium").with_field(selected).pasting_late();
            let capture = captured(&world);
            let outcome = world.replace(&capture, fixed);
            assert!(matches!(outcome, ReplaceOutcome::Applied), "{fixed}: {outcome:?}");
            assert_eq!(world.field_text(), format!("{fixed} too the store tomorow."));
            assert_eq!(world.copied(), "Rhyan's own copy");
        }

        let world = World::new("chromium").with_field(formatted("you you are here", "npm ci")).pasting_late();
        let capture = captured(&world);
        let fixed = "you are here\nnpm ci";
        let outcome = world.proofread(&capture, fixed);
        assert!(matches!(outcome, ReplaceOutcome::Applied), "{outcome:?}");
        assert!(world.field_text().starts_with(fixed), "{}", world.field_text());
        assert_eq!(world.copied(), "Rhyan's own copy");
    }

    #[test]
    fn a_fix_that_changes_nothing_is_applied_without_a_paste() {
        let world = World::new("gedit").with_field(field("They’re going"));
        let capture = captured(&world);
        world.clear_keys();
        assert!(matches!(world.replace(&capture, "They’re going"), ReplaceOutcome::Applied));
        assert!(world.keys_sent().is_empty());
        assert_eq!(world.clipboard_offers(), 0);
    }
}
