//! A fake desktop, accessibility bus and clipboard for the chains' tests. Keys sent to the fake
//! window act as an app would: the copy key copies its selection, and Ctrl+V pastes the clipboard
//! over it. A pretend user can act right after any [`Moment`] of a replacement.

use super::atspi::{Field, FieldId, Fields, Moved, ReadError};
use super::capture::{self, Services};
use super::clipboard::fake::FakeClipboard;
pub use super::clipboard::fake::Moment;
use super::desktop::{Capabilities, Desktop, DesktopError, SetupCheck, Shortcut, Subscription, WindowRef};
use super::{Capture, replace};
use crate::platform::{PlatformError, Rect, ReplaceOutcome};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn window(app_id: &str) -> WindowRef {
    WindowRef {
        handle: "0x562229d30760".into(),
        pid: 4242,
        app_id: app_id.into(),
        title: "Notes".into(),
        rect: Some(Rect { x: 12.0, y: 38.0, width: 1256.0, height: 750.0 }),
        xwayland: false,
        tags: Vec::new(),
    }
}

/// An editable field whose selection, from its start, is `selected`.
pub fn field(selected: &str) -> Field {
    Field {
        id: FieldId { bus: ":1.42".into(), path: "/org/a11y/atspi/accessible/17".into() },
        editable: true,
        password: false,
        start: 0,
        end: selected.chars().count() as i32,
        selected: selected.into(),
        caret: selected.chars().count() as i32,
        bounds: None,
        window_bounds: None,
        code: Vec::new(),
        rich: None,
        runs: Vec::new(),
        objects: Vec::new(),
        embedded: false,
    }
}

#[derive(Default)]
pub struct FakeFields {
    field: Mutex<Option<Field>>,
    sentence: Mutex<Option<Field>>,
    /// The field's whole text.
    content: Mutex<String>,
    /// The app doesn't answer, as when it's frozen.
    frozen: std::sync::atomic::AtomicBool,
    /// Each time SuperEditr asked apps to report changes (true) or to stop (false).
    reporting: Mutex<Vec<bool>>,
    /// The app moves its selection as asked, then back to where it was a moment later.
    selection_moves_back: Mutex<bool>,
    /// What the app says to every request to move its selection, when it doesn't move it.
    selection_answer: Mutex<Option<Moved>>,
    /// What the selection holds, in the same place, once the app has been asked to move it.
    edited_when_asked: Mutex<Option<String>>,
    /// Another field of the same window, once the user has moved focus there, and what it holds.
    /// `field` keeps its selection, without focus.
    elsewhere: Mutex<Option<(Field, String)>>,
    /// How many more times the app says its field isn't focused, its window just back in front.
    focus_late: Mutex<usize>,
    /// With a paste the app hasn't acted on yet, how many more waits for a change it takes.
    late_paste: Mutex<Option<usize>>,
    clipboard: Arc<FakeClipboard>,
}

impl FakeFields {
    /// The user clicks into another field of the same window.
    pub fn focus_elsewhere(&self) {
        let mut other = field("");
        other.id.path = "/org/a11y/atspi/accessible/99".into();
        *self.elsewhere.lock().unwrap() = Some((other, String::new()));
    }

    /// The user selects something else in the field.
    pub fn move_selection(&self, start: i32, end: i32) {
        let content = self.content.lock().unwrap().clone();
        let mut fields = self.field.lock().unwrap();
        let field = fields.as_mut().unwrap();
        (field.start, field.end) = (start, end);
        field.selected = content.chars().skip(start as usize).take((end - start) as usize).collect();
    }

    /// The app pastes the clipboard over the selection of the field that has focus.
    fn paste(&self) {
        let pasted = String::from_utf8(self.clipboard.get("text/plain;charset=utf-8").unwrap()).unwrap();
        if let Some((_, text)) = self.elsewhere.lock().unwrap().as_mut() {
            text.push_str(&pasted);
            return;
        }
        let field = self.field.lock().unwrap().clone().unwrap();
        let mut content = self.content.lock().unwrap();
        let chars: Vec<char> = content.chars().collect();
        let (before, after) = (&chars[..field.start as usize], &chars[field.end as usize..]);
        *content = before.iter().copied().chain(pasted.chars()).chain(after.iter().copied()).collect();
    }
}

#[async_trait]
impl Fields for FakeFields {
    async fn focused(&self, _pid: i32) -> Result<Option<Field>, ReadError> {
        if self.frozen.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ReadError::Timeout);
        }
        if let Some((other, _)) = &*self.elsewhere.lock().unwrap() {
            return Ok(Some(other.clone()));
        }
        let field = self.field.lock().unwrap().clone();
        self.clipboard.reached(Moment::FieldRead);
        Ok(field)
    }

    async fn has_focus(&self, id: &FieldId) -> bool {
        let mut late = self.focus_late.lock().unwrap();
        if *late > 0 {
            *late -= 1;
            return false;
        }
        drop(late);
        self.elsewhere.lock().unwrap().is_none()
            && self.field.lock().unwrap().as_ref().is_some_and(|field| field.id == *id)
    }

    async fn text(&self, _id: &FieldId, start: i32, end: i32) -> Result<String, ReadError> {
        let content = self.content.lock().unwrap();
        // An app may clamp such a read or refuse it: this one refuses.
        if end > content.chars().count() as i32 {
            return Err(ReadError::Failed("past the end of the text".into()));
        }
        Ok(content.chars().skip(start as usize).take((end - start).max(0) as usize).collect())
    }

    async fn length(&self, _id: &FieldId) -> Result<i32, ReadError> {
        Ok(self.content.lock().unwrap().chars().count() as i32)
    }

    async fn whole_text(&self, _field: &Field) -> Result<String, ReadError> {
        Ok(self.content.lock().unwrap().clone())
    }

    async fn select(&self, id: &FieldId, start: i32, end: i32) -> Result<Moved, ReadError> {
        if let Some(answer) = *self.selection_answer.lock().unwrap() {
            if let (Some(text), Some(field)) =
                (self.edited_when_asked.lock().unwrap().clone(), self.field.lock().unwrap().as_mut())
            {
                field.selected = text;
            }
            return Ok(answer);
        }
        let content = self.content.lock().unwrap().clone();
        let mut fields = self.field.lock().unwrap();
        let Some(field) = fields.as_mut().filter(|field| field.id == *id) else {
            return Ok(Moved::Refused);
        };
        (field.start, field.end) = (start, end);
        field.selected = content.chars().skip(start as usize).take((end - start) as usize).collect();
        Ok(Moved::Yes)
    }

    async fn selected(&self, id: &FieldId, start: i32, end: i32) -> bool {
        let moves = *self.selection_moves_back.lock().unwrap();
        let fields = self.field.lock().unwrap();
        !moves && fields.as_ref().is_some_and(|field| field.id == *id && (field.start, field.end) == (start, end))
    }

    async fn report_changes(&self, on: bool) {
        self.reporting.lock().unwrap().push(on);
    }

    async fn changed(&self, wait: Duration) {
        tokio::time::sleep(wait.min(Duration::from_millis(2))).await;
        let mut late = self.late_paste.lock().unwrap();
        if let Some(waits) = late.as_mut() {
            *waits -= 1;
        }
        if late.take_if(|waits| *waits == 0).is_some() {
            self.paste();
        }
    }

    async fn select_sentence(&self, _field: &Field) -> Result<Option<Field>, ReadError> {
        let sentence = self.sentence.lock().unwrap().clone();
        if sentence.is_some() {
            *self.field.lock().unwrap() = sentence.clone();
        }
        Ok(sentence)
    }
}

pub struct FakeDesktop {
    target: WindowRef,
    front: Mutex<String>,
    fallback: bool,
    refuse_focus: bool,
    /// What the app copies when sent its copy key; nothing when nothing is selected.
    copies: Option<String>,
    /// Whether Ctrl+V pastes the clipboard into the field.
    pastes: bool,
    /// The app acts on Ctrl+V only after SuperEditr has looked at the field a few times.
    late: bool,
    /// The HTML on the clipboard at the last Ctrl+V, if any.
    pasted_html: Mutex<Option<String>>,
    keys: Mutex<Vec<String>>,
    focus_requests: Mutex<usize>,
    clipboard: Arc<FakeClipboard>,
    fields: Arc<FakeFields>,
}

#[async_trait]
impl Desktop for FakeDesktop {
    fn name(&self) -> &'static str {
        "fake"
    }

    async fn capabilities(&self, _window: &WindowRef) -> Capabilities {
        if self.fallback { Capabilities::default() } else { Capabilities { send_keys: true, focus: true } }
    }

    fn front_window(&self) -> Result<WindowRef, DesktopError> {
        if self.fallback {
            return Err(DesktopError::Unsupported);
        }
        // Anything else in front is SuperEditr's panel.
        let front = self.front.lock().unwrap().clone();
        if front == self.target.handle {
            Ok(self.target.clone())
        } else {
            Ok(WindowRef { handle: front, pid: 1, app_id: "supereditr".into(), ..self.target.clone() })
        }
    }

    fn watch_front_window(&self, _on_change: Box<dyn Fn(WindowRef) + Send + Sync>) -> Subscription {
        Subscription::none()
    }

    fn cursor(&self) -> Result<(f64, f64), DesktopError> {
        Ok((640.0, 400.0))
    }

    fn place_overlay(&self, _at: Rect, _shown: bool) -> Result<(), DesktopError> {
        Ok(())
    }

    async fn focus(&self, window: &WindowRef) -> Result<(), DesktopError> {
        *self.focus_requests.lock().unwrap() += 1;
        if !self.refuse_focus {
            *self.front.lock().unwrap() = window.handle.clone();
        }
        Ok(())
    }

    async fn focus_overlay(&self) -> Result<(), DesktopError> {
        Ok(())
    }

    async fn send_shortcut(&self, _window: &WindowRef, keys: Shortcut) -> Result<(), DesktopError> {
        let mods = if keys.modifiers == crate::double_press::CONTROL { "CTRL" } else { "?" };
        self.keys.lock().unwrap().push(format!("{mods} {}", keys.key));
        match keys.key.as_str() {
            "C" | "Insert" => {
                if let Some(text) = &self.copies {
                    self.clipboard.copy_from_app(text);
                }
            }
            "V" if self.pastes => {
                *self.pasted_html.lock().unwrap() =
                    self.clipboard.get("text/html").map(|html| String::from_utf8(html).unwrap());
                if self.late {
                    *self.fields.late_paste.lock().unwrap() = Some(3);
                } else {
                    self.fields.paste();
                    self.clipboard.reached(Moment::Pasted);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn setup_status(&self) -> Vec<SetupCheck> {
        Vec::new()
    }
}

/// An app's window, its focused field and the clipboard, with the user's own copy on it.
pub struct World {
    desktop: FakeDesktop,
    fields: Arc<FakeFields>,
    pub clipboard: Arc<FakeClipboard>,
}

impl World {
    pub fn new(app_id: &str) -> Self {
        let clipboard = Arc::new(FakeClipboard::holding(&[
            ("text/plain;charset=utf-8", b"Rhyan's own copy"),
            ("text/html", b"<b>Rhyan's</b> own copy"),
        ]));
        let fields = Arc::new(FakeFields { clipboard: clipboard.clone(), ..FakeFields::default() });
        let target = window(app_id);
        let desktop = FakeDesktop {
            front: Mutex::new(target.handle.clone()),
            target,
            fallback: false,
            refuse_focus: false,
            copies: None,
            pastes: false,
            late: false,
            pasted_html: Mutex::default(),
            keys: Mutex::default(),
            focus_requests: Mutex::default(),
            clipboard: clipboard.clone(),
            fields: fields.clone(),
        };
        Self { desktop, fields, clipboard }
    }

    pub fn with_field(self, field: Field) -> Self {
        *self.fields.content.lock().unwrap() = format!("{} too the store tomorow.", field.selected);
        *self.fields.field.lock().unwrap() = Some(field);
        self
    }

    pub fn with_sentence(self, field: Field) -> Self {
        *self.fields.sentence.lock().unwrap() = Some(field);
        self
    }

    pub fn copying(mut self, text: &str) -> Self {
        self.desktop.copies = Some(text.into());
        self
    }

    pub fn pasting(mut self) -> Self {
        self.desktop.pastes = true;
        self
    }

    /// The app pastes, but only some time after Ctrl+V.
    pub fn pasting_late(mut self) -> Self {
        self.desktop.late = true;
        self.pasting()
    }

    /// Has the user act right after the `nth` `moment` from now.
    pub fn user_acts(
        &self,
        moment: Moment,
        nth: usize,
        act: impl FnOnce(&FakeClipboard, &FakeFields) + Send + 'static,
    ) {
        let fields = self.fields.clone();
        self.clipboard.user_acts(moment, nth, move |clipboard| act(clipboard, &fields));
    }

    /// The text of the field the user moved focus to, if they did.
    pub fn text_elsewhere(&self) -> Option<String> {
        self.fields.elsewhere.lock().unwrap().as_ref().map(|(_, text)| text.clone())
    }

    /// The text on the clipboard.
    pub fn copied(&self) -> String {
        String::from_utf8(self.clipboard.get("text/plain;charset=utf-8").unwrap()).unwrap()
    }

    /// The app hears that its window is back a few looks after the desktop put it in front.
    pub fn focusing_late(self, looks: usize) -> Self {
        *self.fields.focus_late.lock().unwrap() = looks;
        self
    }

    pub fn refusing_focus(mut self) -> Self {
        self.desktop.refuse_focus = true;
        self
    }

    /// The app stops answering AT-SPI, and copies nothing.
    pub fn frozen(self) -> Self {
        self.fields.frozen.store(true, std::sync::atomic::Ordering::Relaxed);
        self
    }

    /// Each time SuperEditr asked apps to report changes (true) or to stop (false).
    pub fn change_reports(&self) -> Vec<bool> {
        self.fields.reporting.lock().unwrap().clone()
    }

    /// The app moves its selection as asked, and a moment later back to where it had it.
    pub fn moving_its_selection_back(self) -> Self {
        *self.fields.selection_moves_back.lock().unwrap() = true;
        self
    }

    /// The app doesn't move its selection when asked, and answers `answer`.
    pub fn answering_a_selection(self, answer: Moved) -> Self {
        *self.fields.selection_answer.lock().unwrap() = Some(answer);
        self
    }

    /// The selection's text changes to `text`, in the same place, by the time the app answers a
    /// request to move it.
    pub fn edited_when_asked_to_select(self, text: &str) -> Self {
        *self.fields.edited_when_asked.lock().unwrap() = Some(text.into());
        self
    }

    pub fn on_fallback(mut self) -> Self {
        self.desktop.fallback = true;
        self
    }

    fn services(&self) -> Services<'_> {
        Services { desktop: &self.desktop, fields: self.fields.as_ref(), clipboard: self.clipboard.as_ref() }
    }

    pub fn capture(&self, allow_copy: bool, select_sentence: bool) -> Result<Capture, PlatformError> {
        tauri::async_runtime::block_on(capture::capture(&self.services(), allow_copy, select_sentence))
    }

    /// Replaces the selection with a rewrite of it.
    pub fn replace(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        tauri::async_runtime::block_on(replace::replace(
            &self.services(),
            capture,
            text,
            false,
            crate::platform::ReplaceMode::Apply,
        ))
    }

    /// Replaces the selection with a proofread of it.
    pub fn proofread(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        tauri::async_runtime::block_on(replace::replace(
            &self.services(),
            capture,
            text,
            true,
            crate::platform::ReplaceMode::Apply,
        ))
    }

    pub fn quick_fix(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        let run = crate::platform::QuickFix::new(std::time::Instant::now() + Duration::from_secs(5));
        tauri::async_runtime::block_on(replace::replace(
            &self.services(),
            capture,
            text,
            true,
            crate::platform::ReplaceMode::QuickFix(&run),
        ))
    }

    pub fn keys_sent(&self) -> Vec<String> {
        self.desktop.keys.lock().unwrap().clone()
    }

    pub fn clear_keys(&self) {
        self.desktop.keys.lock().unwrap().clear();
        *self.clipboard.offers_made.lock().unwrap() = 0;
    }

    /// The HTML the last paste carried, if it carried any.
    pub fn pasted_html(&self) -> Option<String> {
        self.desktop.pasted_html.lock().unwrap().clone()
    }

    pub fn clipboard_offers(&self) -> usize {
        *self.clipboard.offers_made.lock().unwrap()
    }

    pub fn focus_requests(&self) -> usize {
        *self.desktop.focus_requests.lock().unwrap()
    }

    pub fn field_text(&self) -> String {
        self.fields.content.lock().unwrap().clone()
    }

    /// SuperEditr's panel takes focus, as during a review started with the shortcut.
    pub fn put_panel_in_front(&self) {
        *self.desktop.front.lock().unwrap() = "0xpanel".into();
    }

    /// The user selects something else in the field.
    pub fn select(&self, start: i32, end: i32) {
        self.fields.move_selection(start, end);
    }
}
