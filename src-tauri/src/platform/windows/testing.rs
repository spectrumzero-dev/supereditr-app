//! A pretend desktop for testing the capture and replace chains: one app window holding a document
//! with a selection, SuperEditr's panel, UI Automation over the document, and a clipboard.

use super::Capture;
use super::capture::{self, Acting, Desktop, InputWatch, Key, Services};
use super::clipboard::fake::Fake;
use super::clipboard::{CF_UNICODETEXT, Clipboard, Raw, utf16z};
use super::replace;
use super::uia::{CONTEXT, CallError, Field, Fields, PxRect, ReadError, Recheck};
use super::window::WindowRef;
use crate::platform::{PlatformError, ReplaceOutcome};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HTML: u32 = 0xC100;

/// A field holding `text`, all of it selected.
pub fn field(text: &str) -> Field {
    let units: Vec<u16> = text.encode_utf16().collect();
    Field {
        token: 0,
        pid: 42,
        control_type: 50004,
        runtime_id: vec![42, 0x1_0000, 7],
        // The test app's window.
        root_window: Some(100),
        class: String::new(),
        framework: "Win32".into(),
        name: String::new(),
        password: false,
        read_only: Some(false),
        composition: false,
        ranges: 1,
        start: 0,
        end: units.len(),
        text: units,
        before: Vec::new(),
        after: Vec::new(),
        bounds: Some(PxRect { left: 200, top: 300, right: 260, bottom: 320 }),
        element_bounds: None,
        rich: None,
        runs: Vec::new(),
        formatting_unread: false,
    }
}

/// A field in a web page holding `elements`, all of it selected, with the formatting the elements
/// give it. Its text is what Chromium's would be: an empty paragraph's line break is also the break
/// between the blocks around it.
pub fn formatted_field(elements: &[super::formatting::Element]) -> Field {
    use super::formatting::{empty_lines_shared, rich_of};
    web_field_reading(&empty_lines_shared(rich_of(elements)).text, elements)
}

/// A field in a web page whose text is `text`, all of it selected, with `elements` read for its
/// formatting as the app reads a browser's: used only when they read as `text`.
pub fn web_field_reading(text: &str, elements: &[super::formatting::Element]) -> Field {
    let (read, unread) = super::formatting::read(text, elements);
    let mut field = field(text);
    field.framework = "Chrome".into();
    if let Some(read) = read {
        field.rich = Some(read.root);
        field.runs = read.runs;
    }
    field.formatting_unread = unread;
    field
}

/// Text in a web field, drawn bold when `bold`.
pub fn web_text(text: &str, bold: bool) -> super::formatting::Element {
    use super::formatting::{Content, Element, Leaf, Style, TEXT};
    let style = Style { bold, ..Style::default() };
    Element {
        control_type: TEXT,
        content: Content::Text(Leaf { text: text.into(), offset: 0, style }),
        ..Element::default()
    }
}

/// An element of a web field holding `children`: `control_type` with Chromium's `role` for it.
pub fn web_element(
    control_type: i32,
    role: &str,
    children: Vec<super::formatting::Element>,
) -> super::formatting::Element {
    use super::formatting::{Content, Element};
    Element { control_type, role: role.into(), content: Content::Children(children), ..Element::default() }
}

/// A web field's paragraph with bold and a link in it, then a bulleted list:
/// "Rhyan 👋🏽 said their going **today**. Kyndal have read [the notes](https://example.com/notes)."
pub fn formatted_paragraph_and_list() -> Vec<super::formatting::Element> {
    use super::formatting::{Element, HYPERLINK, LIST, LIST_ITEM};
    let link = Element {
        href: Some("https://example.com/notes".into()),
        ..web_element(HYPERLINK, "link", vec![web_text("the notes", false)])
    };
    let item = |name: &str| web_element(LIST_ITEM, "listitem", vec![web_text("• ", false), web_text(name, false)]);
    vec![
        web_element(
            50026,
            "paragraph",
            vec![
                web_text("Rhyan 👋🏽 said their going ", false),
                web_text("today", true),
                web_text(". Kyndal have read ", false),
                link,
                web_text(".", false),
            ],
        ),
        web_element(LIST, "list", vec![item("Apples"), item("Pears")]),
    ]
}

/// The smoke test's steps document (tests/ui/composers) in an editable div, as Edge's UI Automation
/// reports it with all of it selected: the selection's text, and the elements. Each paragraph is a
/// group; the empty paragraph holds a line break, which in the text is also the one line break
/// between the paragraph before it and the list.
pub fn edge_steps_document() -> (&'static str, Vec<super::formatting::Element>) {
    use super::formatting::{Content, Element, HYPERLINK, LIST, LIST_ITEM, Leaf, Style, TEXT};
    const GROUP: i32 = 50026;
    let text = |text: &str| web_text(text, false);
    let styled = |text: &str, style: Style| Element {
        control_type: TEXT,
        content: Content::Text(Leaf { text: text.into(), offset: 0, style }),
        ..Element::default()
    };
    let named = |control_type: i32, localized: &str, children: Vec<Element>| Element {
        control_type,
        localized: localized.into(),
        content: Content::Children(children),
        ..Element::default()
    };
    let group = |children: Vec<Element>| named(GROUP, "group", children);
    let item = |marker: &str, children: Vec<Element>| {
        named(LIST_ITEM, "list item", std::iter::once(text(marker)).chain(children).collect())
    };
    let code = Style { code: true, ..Style::default() };
    let elements = vec![
        Element {
            heading: Some(3),
            ..named(TEXT, "heading", vec![styled("Weekly notes", Style { bold: true, ..Style::default() })])
        },
        group(vec![
            text("We fixed teh "),
            named(TEXT, "strong", vec![styled("bold", Style { bold: true, ..Style::default() })]),
            text(" and "),
            named(TEXT, "emphasis", vec![styled("italic", Style { italic: true, ..Style::default() })]),
            text(" text and the "),
            Element { href: Some("https://example.com/notes".into()), ..named(HYPERLINK, "link", vec![text("notes")]) },
            text(" with "),
            named(TEXT, "code", vec![styled("make teh", code)]),
            text(" too."),
        ]),
        group(vec![text("\n")]),
        named(
            LIST,
            "list",
            vec![
                item("• ", vec![group(vec![text("Apples")])]),
                item(
                    "• ",
                    vec![
                        group(vec![text("Pears")]),
                        named(LIST, "list", vec![item("◦ ", vec![group(vec![text("Ripe ones")])])]),
                    ],
                ),
                item("• ", vec![group(vec![text("Plums")])]),
            ],
        ),
        named(
            LIST,
            "list",
            vec![
                item("1. ", vec![group(vec![text("First step")])]),
                item("2. ", vec![group(vec![text("Secend step")])]),
            ],
        ),
        named(GROUP, "blockquote", vec![group(vec![text("Quoted line with realy good news for teh team.")])]),
        group(vec![named(TEXT, "code", vec![styled("let teh = 1;", code)])]),
        group(vec![text("Line one"), text("\n"), text("Line two after a break.")]),
        group(vec![text("See you you soon.")]),
    ];
    let selected = "Weekly notes\nWe fixed teh bold and italic text and the notes with make teh too.\n• Apples\n• Pears\n\
                    ◦ Ripe ones\n• Plums\n1. First step\n2. Secend step\nQuoted line with realy good news for teh team.\n\
                    let teh = 1;\nLine one\nLine two after a break.\nSee you you soon.";
    (selected, elements)
}

type Stored = (u64, u64, (usize, usize));

#[derive(Default)]
struct Document {
    text: Vec<u16>,
    selection: (usize, usize),
    /// Which element has focus; a new one means focus moved.
    element: u64,
}

/// How the app answers a request to select words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selecting {
    Yes,
    /// The field's search finds nothing.
    Refused,
    /// The field's search finds nothing for the words that start at this unit, as Chromium's
    /// stepping can't reach a place inside a list item's number.
    RefusedAt(usize),
    /// The app selects the words and then moves the selection back to where it was.
    MovesBack,
    /// The app selects the words, but its next this many reads of the selection still report the
    /// one before, as a busy Chromium's UI Automation does until the page tells it of the change.
    ReportsLate(usize),
}

pub struct World {
    image: String,
    app: WindowRef,
    panel: WindowRef,
    foreground: Arc<Mutex<Option<WindowRef>>>,
    doc: Arc<Mutex<Document>>,
    /// The field's other properties, or None when UI Automation finds no field.
    template: Mutex<Option<Field>>,
    /// The latest read: its token, the focused element, and the selection.
    stored: Mutex<Option<Stored>>,
    tokens: AtomicU64,
    reads: AtomicUsize,
    late: AtomicUsize,
    keys: Mutex<Vec<String>>,
    copying: Mutex<Option<String>>,
    /// The app takes this long to act on each copy key.
    copy_delay: Mutex<Option<Duration>>,
    paste_lands: AtomicBool,
    /// Ctrl+V lands only for this many more pastes.
    pastes_left: AtomicUsize,
    /// Pastes sent so far, and how long the read back after paste number `.0` (from 1) takes.
    pastes: AtomicUsize,
    read_back_after_paste: Mutex<Option<(usize, Duration)>>,
    selecting: Mutex<Selecting>,
    /// Each selection the app was asked to make.
    selections: Mutex<Vec<(usize, usize)>>,
    /// The selection reads still report, and for how many more reads.
    reported_late: Mutex<Option<((usize, usize), usize)>>,
    /// Each place the field was asked whether it could select, without selecting it.
    placings: Mutex<Vec<(usize, usize)>>,
    refusing_focus: AtomicBool,
    elevated: AtomicBool,
    caret: AtomicBool,
    focus_requests: AtomicUsize,
    on_focus: Mutex<Option<(usize, usize)>>,
    /// The time each read of the focused field was given.
    read_limits: Mutex<Vec<Duration>>,
    /// How many more answered reads find the field with nothing selected.
    blank_answers: AtomicUsize,
    /// How many more rechecks answer without the field's text.
    rechecks_without_text: AtomicUsize,
    /// Runs while SuperEditr waits for the user to let go of their modifiers.
    on_release: Mutex<Option<Hook>>,
    /// Runs while the focused field is read.
    on_read: Mutex<Option<Hook>>,
    /// How long the app takes to answer the next read of the focused field, and the next read back
    /// of its text; each answers at once when None.
    next_read_takes: Mutex<Option<Duration>>,
    next_read_back_takes: Mutex<Option<Duration>>,
    /// How long the app takes to answer the next question of whether the field has focus.
    next_focus_check_takes: Mutex<Option<Duration>>,
    /// How long the app takes to answer each read back of its text that `next_read_back_takes`
    /// doesn't cover.
    read_backs_take: Mutex<Option<Duration>>,
    /// The app never answers a read of the focused field, or of its text.
    reads_hang: AtomicBool,
    read_backs_hang: AtomicBool,
    /// UI Automation is inside a call the app hasn't answered until then: it refuses others, as the
    /// worker in `uia.rs` does.
    busy_until: Mutex<Option<Instant>>,
    /// Counts the user's other keyboard and mouse input, which SuperEditr ignores.
    inputs: Arc<AtomicUsize>,
    /// Counts the copy keys the user pressed themselves.
    copy_keys: Arc<AtomicUsize>,
    /// The user presses Ctrl+C themselves while SuperEditr waits for the app to copy.
    copy_during_wait: AtomicBool,
    /// How many of SuperEditr's own changes to the app (`Desktop::acting`) are under way, how many
    /// began, and how many copy keys were sent with none under way.
    acting: Arc<AtomicUsize>,
    actings: AtomicUsize,
    copies_not_set_aside: AtomicUsize,
    pub clipboard: Clipboard<Fake>,
}

type Hook = Box<dyn FnOnce(&World) + Send>;

/// Another app's window.
const OTHER_WINDOW: WindowRef = WindowRef { hwnd: 300, pid: 77 };

impl World {
    pub fn new(image: &str) -> Self {
        let app = WindowRef { hwnd: 100, pid: 42 };
        World {
            image: image.into(),
            app,
            panel: WindowRef { hwnd: 900, pid: std::process::id() },
            foreground: Arc::new(Mutex::new(Some(app))),
            doc: Arc::default(),
            template: Mutex::new(None),
            stored: Mutex::new(None),
            tokens: AtomicU64::new(0),
            reads: AtomicUsize::new(0),
            late: AtomicUsize::new(0),
            keys: Mutex::default(),
            copying: Mutex::new(None),
            copy_delay: Mutex::new(None),
            paste_lands: AtomicBool::new(true),
            pastes_left: AtomicUsize::new(usize::MAX),
            pastes: AtomicUsize::new(0),
            read_back_after_paste: Mutex::new(None),
            selecting: Mutex::new(Selecting::Yes),
            selections: Mutex::default(),
            reported_late: Mutex::new(None),
            placings: Mutex::default(),
            refusing_focus: AtomicBool::new(false),
            elevated: AtomicBool::new(false),
            caret: AtomicBool::new(true),
            focus_requests: AtomicUsize::new(0),
            on_focus: Mutex::new(None),
            on_release: Mutex::new(None),
            on_read: Mutex::new(None),
            next_read_takes: Mutex::new(None),
            next_read_back_takes: Mutex::new(None),
            next_focus_check_takes: Mutex::new(None),
            read_backs_take: Mutex::new(None),
            reads_hang: AtomicBool::new(false),
            read_backs_hang: AtomicBool::new(false),
            busy_until: Mutex::new(None),
            inputs: Arc::default(),
            copy_keys: Arc::default(),
            copy_during_wait: AtomicBool::new(false),
            acting: Arc::default(),
            actings: AtomicUsize::new(0),
            copies_not_set_aside: AtomicUsize::new(0),
            blank_answers: AtomicUsize::new(0),
            rechecks_without_text: AtomicUsize::new(0),
            read_limits: Mutex::default(),
            clipboard: Clipboard::new(Fake::with(&[
                (CF_UNICODETEXT, &utf16z("Rhyan's own copy")),
                (HTML, b"<b>Rhyan's own copy</b>"),
            ])),
        }
    }

    /// A field whose whole text is selected, with `field`'s properties.
    pub fn with_field(self, field: Field) -> Self {
        {
            let mut doc = self.doc.lock().unwrap();
            doc.text = field.text.clone();
            doc.selection = (0, doc.text.len());
        }
        *self.template.lock().unwrap() = Some(field);
        self
    }

    /// An editable field holding `text`, with the first `selected` in it selected.
    pub fn with_document(self, text: &str, selected: &str) -> Self {
        let start = text.find(selected).map_or(0, |at| text[..at].encode_utf16().count());
        let world = self.with_field(field(text));
        world.doc.lock().unwrap().selection = (start, start + selected.encode_utf16().count());
        world
    }

    pub fn select(self, start: usize, end: usize) -> Self {
        self.select_now(start, end);
        self
    }

    pub fn select_now(&self, start: usize, end: usize) {
        self.doc.lock().unwrap().selection = (start, end);
    }

    /// The app answers its first `n` reads with no field, as Chromium does.
    pub fn answering_late(self, n: usize) -> Self {
        self.late.store(n, Ordering::SeqCst);
        self
    }

    /// The app's first `n` answers show its field with nothing selected, as a browser still
    /// building its accessibility tree can.
    pub fn answering_blank(self, n: usize) -> Self {
        self.blank_answers.store(n, Ordering::SeqCst);
        self
    }

    /// The app takes `takes` to answer the next read of its focused field, as a freshly started
    /// browser can on a slow machine.
    pub fn read_takes(&self, takes: Duration) {
        *self.next_read_takes.lock().unwrap() = Some(takes);
    }

    /// The app never answers a read of its focused field.
    pub fn never_answering(self) -> Self {
        self.reads_hang.store(true, Ordering::SeqCst);
        self
    }

    /// UI Automation is still inside an earlier call to the app, such as the one made when its
    /// window came to the front, which the app answers `after` that.
    pub fn still_answering_an_earlier_call(self, after: Duration) -> Self {
        *self.busy_until.lock().unwrap() = Some(Instant::now() + after);
        self
    }

    /// The app takes `takes` to answer the next read back of its text, after a paste.
    pub fn read_back_takes(&self, takes: Duration) {
        *self.next_read_back_takes.lock().unwrap() = Some(takes);
    }

    /// The app takes `takes` to answer the next question of whether the field has focus, as a busy
    /// browser can while it's in front all along.
    pub fn focus_check_takes(&self, takes: Duration) {
        *self.next_focus_check_takes.lock().unwrap() = Some(takes);
    }

    /// The app never answers whether the field has focus.
    pub fn focus_check_never_answers(&self) {
        self.focus_check_takes(HANG);
    }

    /// UI Automation is inside another call to the app from now on, which the app answers `after`
    /// that.
    pub fn busy_with_another_call(&self, after: Duration) {
        *self.busy_until.lock().unwrap() = Some(Instant::now() + after);
    }

    /// The app takes `takes` to answer every read back of its text.
    pub fn every_read_back_takes(&self, takes: Duration) {
        *self.read_backs_take.lock().unwrap() = Some(takes);
    }

    /// The app takes `takes` to answer the read back of its text right after paste number `n`,
    /// counting from 1: one step of a proofread applied change by change.
    pub fn read_back_after_paste_takes(&self, n: usize, takes: Duration) {
        *self.read_back_after_paste.lock().unwrap() = Some((n, takes));
    }

    /// The app never answers a read back of its text.
    pub fn read_back_never_answers(&self) {
        self.read_backs_hang.store(true, Ordering::SeqCst);
    }

    /// One UI Automation call to the app, as the worker in `uia.rs` makes it: refused while an
    /// earlier call is still waiting, and timed out when the app takes longer than `limit`, after
    /// which the worker stays busy until the app answers.
    fn call(&self, limit: Duration, takes: Option<Duration>) -> Result<(), ReadError> {
        if self.busy_until.lock().unwrap().is_some_and(|until| Instant::now() < until) {
            return Err(ReadError::Call(CallError::Wedged));
        }
        match takes {
            Some(takes) if takes > limit => {
                std::thread::sleep(limit);
                *self.busy_until.lock().unwrap() = Some(Instant::now() + (takes - limit));
                Err(ReadError::Call(CallError::Timeout))
            }
            Some(takes) => {
                std::thread::sleep(takes);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// The app copies `text` when sent the copy key.
    pub fn copying(self, text: &str) -> Self {
        *self.copying.lock().unwrap() = Some(text.into());
        self
    }

    /// The app copies `text` when sent the copy key, but only `after` that, as a busy app does.
    pub fn copying_late(self, text: &str, after: Duration) -> Self {
        *self.copy_delay.lock().unwrap() = Some(after);
        self.copying(text)
    }

    /// Ctrl+V reaches the app, which pastes too late to verify.
    pub fn pasting_late(self) -> Self {
        self.paste_lands.store(false, Ordering::SeqCst);
        self
    }

    /// Only the first `n` pastes land; later ones reach the app too late to verify.
    pub fn landing_pastes(self, n: usize) -> Self {
        self.pastes_left.store(n, Ordering::SeqCst);
        self
    }

    pub fn selecting(self, how: Selecting) -> Self {
        *self.selecting.lock().unwrap() = how;
        self
    }

    /// Each selection the app was asked to make, as UTF-16 units of the document.
    pub fn selections(&self) -> Vec<(usize, usize)> {
        self.selections.lock().unwrap().clone()
    }

    /// Each place the field was asked whether it could select, as UTF-16 units of the document.
    pub fn placings(&self) -> Vec<(usize, usize)> {
        self.placings.lock().unwrap().clone()
    }

    /// Focus moves to another control in the app's window, such as its address bar.
    pub fn focus_another_control(&self) {
        self.doc.lock().unwrap().element += 1;
    }

    /// Puts another app's private format on the clipboard beside the text and HTML.
    pub fn with_private_clipboard_format(self, format: u32, data: &[u8]) -> Self {
        self.clipboard.raw().put(format, data);
        self
    }

    /// The clipboard's bytes in `format`.
    pub fn clipboard_format(&self, format: u32) -> Option<Vec<u8>> {
        self.clipboard.raw().get(format)
    }

    pub fn refusing_focus(self) -> Self {
        self.refusing_focus.store(true, Ordering::SeqCst);
        self
    }

    pub fn elevated(self) -> Self {
        self.elevated.store(true, Ordering::SeqCst);
        self
    }

    pub fn no_caret(&self) {
        self.caret.store(false, Ordering::SeqCst);
    }

    pub fn window(&self) -> WindowRef {
        self.app
    }

    pub fn put_panel_in_front(&self) {
        *self.foreground.lock().unwrap() = Some(self.panel);
    }

    /// Coming back to the window selects `start..end`.
    pub fn on_focus_select(&self, start: usize, end: usize) {
        *self.on_focus.lock().unwrap() = Some((start, end));
    }

    /// The user changes the selection while the clipboard is being put aside.
    pub fn during_snapshot_select(&self, start: usize, end: usize) {
        let doc = self.doc.clone();
        *self.clipboard.raw().during_read.lock().unwrap() =
            Some(Box::new(move |_| doc.lock().unwrap().selection = (start, end)));
    }

    /// The user does something while SuperEditr waits for them to let go of the apply key's
    /// modifiers, after the fix went on the clipboard and just before the paste.
    pub fn while_modifiers_held(&self, act: impl FnOnce(&World) + Send + 'static) {
        *self.on_release.lock().unwrap() = Some(Box::new(act));
    }

    /// The app runs in process `pid`, which SuperEditr hasn't read in yet.
    pub fn in_process(mut self, pid: u32) -> Self {
        self.app.pid = pid;
        *self.foreground.lock().unwrap() = Some(self.app);
        self
    }

    pub fn read_limits(&self) -> Vec<Duration> {
        self.read_limits.lock().unwrap().clone()
    }

    /// The next `n` rechecks of the selection find no text, as Chromium answers right after its
    /// window comes back to the front.
    pub fn rechecks_without_text(&self, n: usize) {
        self.rechecks_without_text.store(n, Ordering::SeqCst);
    }

    /// Another window comes to the front: the user switched, or an app took the focus.
    pub fn other_window_in_front(&self) {
        *self.foreground.lock().unwrap() = Some(OTHER_WINDOW);
    }

    /// Another window comes to the front while the focused field is being read.
    pub fn other_window_in_front_during_read(&self) {
        let foreground = self.foreground.clone();
        *self.on_read.lock().unwrap() = Some(Box::new(move |_| *foreground.lock().unwrap() = Some(OTHER_WINDOW)));
    }

    /// The user types, presses Esc or uses the mouse: no copy key.
    pub fn user_input(&self) {
        self.inputs.fetch_add(1, Ordering::SeqCst);
    }

    /// The user presses Ctrl+C themselves right after SuperEditr's copy key, while it waits.
    pub fn user_presses_copy_during_the_wait(&self) {
        self.copy_during_wait.store(true, Ordering::SeqCst);
    }

    /// Another window comes to the front while the clipboard is being put aside.
    pub fn other_window_in_front_during_snapshot(&self) {
        let foreground = self.foreground.clone();
        *self.clipboard.raw().during_read.lock().unwrap() =
            Some(Box::new(move |_| *foreground.lock().unwrap() = Some(OTHER_WINDOW)));
    }

    /// A Ctrl+V the app received earlier and hadn't acted on reaches the field now, pasting what's on
    /// the clipboard at this moment.
    pub fn paste_now(&self) {
        if let Some(text) = self.clipboard.raw().text() {
            let mut doc = self.doc.lock().unwrap();
            let (start, end) = doc.selection;
            let pasted: Vec<u16> = text.replace("\r\n", "\n").encode_utf16().collect();
            let len = pasted.len();
            doc.text.splice(start..end, pasted);
            doc.selection = (start + len, start + len);
        }
    }

    pub fn user_copies_during_snapshot(&self, text: &str) {
        let text = text.to_string();
        *self.clipboard.raw().after_close.lock().unwrap() = Some(Box::new(move |fake| fake.copy_from_app(&text)));
    }

    pub fn clipboard_too_big(&self) {
        self.clipboard.raw().too_large.store(true, Ordering::SeqCst);
    }

    fn services(&self) -> Services<'_, Fake> {
        Services { desktop: self, fields: self, clipboard: &self.clipboard }
    }

    pub fn capture(&self, allow_copy: bool) -> Result<Capture, PlatformError> {
        capture::capture(&self.services(), allow_copy)
    }

    /// Gives focus back to the captured field, as before a replacement.
    pub fn hand_back(&self, capture: &Capture) -> Result<(), String> {
        let (window, field) = (capture.window.unwrap(), capture.field.as_ref().unwrap());
        replace::hand_back(&self.services(), &capture.bundle_id, window, field)
    }

    pub fn replace(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        self.clear_keys();
        replace::replace(
            &self.services(),
            capture,
            text,
            false,
            replace::Clip::Restore,
            crate::platform::ReplaceMode::Apply,
        )
    }

    /// Applies `text` as a proofread of the capture.
    pub fn proofread(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        self.clear_keys();
        replace::replace(
            &self.services(),
            capture,
            text,
            true,
            replace::Clip::Restore,
            crate::platform::ReplaceMode::Apply,
        )
    }

    pub fn quick_fix(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        let run = crate::platform::QuickFix::new(std::time::Instant::now() + Duration::from_secs(5));
        self.quick_fix_run(capture, text, &run)
    }

    pub fn quick_fix_run(&self, capture: &Capture, text: &str, run: &crate::platform::QuickFix) -> ReplaceOutcome {
        self.clear_keys();
        replace::replace(
            &self.services(),
            capture,
            text,
            false,
            replace::Clip::Restore,
            crate::platform::ReplaceMode::QuickFix(run),
        )
    }

    /// The user chose to replace without their clipboard put aside.
    pub fn replace_anyway(&self, capture: &Capture, text: &str) -> ReplaceOutcome {
        self.clear_keys();
        replace::replace(
            &self.services(),
            capture,
            text,
            false,
            replace::Clip::Leave,
            crate::platform::ReplaceMode::Apply,
        )
    }

    /// The app that put the clipboard's text there takes `wait` to render it.
    /// The clipboard snapshot's reader, SuperEditr's own program, takes `wait` to start.
    pub fn clipboard_reader_starts_after(&self, wait: Duration) {
        *self.clipboard.raw().start_after.lock().unwrap() = Some(wait);
    }

    pub fn clipboard_owner_stalls(&self, wait: Duration) {
        *self.clipboard.raw().stall.lock().unwrap() = Some((CF_UNICODETEXT, wait));
    }

    /// Whether another app could open the clipboard now.
    pub fn clipboard_is_free(&self) -> bool {
        let raw = self.clipboard.raw();
        let open = raw.open();
        if open {
            raw.close();
        }
        open
    }

    /// How many times a format was read from the clipboard.
    pub fn clipboard_reads(&self) -> usize {
        self.clipboard.raw().reads.load(Ordering::SeqCst)
    }

    pub fn keys_sent(&self) -> Vec<String> {
        self.keys.lock().unwrap().clone()
    }

    /// How many of SuperEditr's own changes to the app began, and how many copy keys were sent
    /// outside one.
    pub fn actings(&self) -> (usize, usize) {
        (self.actings.load(Ordering::SeqCst), self.copies_not_set_aside.load(Ordering::SeqCst))
    }

    pub fn clear_keys(&self) {
        self.keys.lock().unwrap().clear();
    }

    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub fn focus_requests(&self) -> usize {
        self.focus_requests.load(Ordering::SeqCst)
    }

    pub fn document(&self) -> String {
        String::from_utf16_lossy(&self.doc.lock().unwrap().text)
    }

    pub fn clipboard_text(&self) -> Option<String> {
        self.clipboard.raw().text()
    }

    pub fn clipboard_has_html(&self) -> bool {
        self.clipboard.raw().get(HTML).is_some()
    }

    /// The clipboard's HTML Format bytes.
    pub fn clipboard_html(&self) -> Option<Vec<u8>> {
        self.clipboard.raw().get(HTML)
    }

    /// How many times SuperEditr emptied the clipboard to write to it.
    pub fn clipboard_writes(&self) -> usize {
        self.clipboard.raw().empties.load(Ordering::SeqCst)
    }

    fn app_in_front(&self) -> bool {
        *self.foreground.lock().unwrap() == Some(self.app)
    }
}

/// How long an app that never answers takes: longer than any test runs.
const HANG: Duration = Duration::from_secs(3600);

impl World {
    /// Whether the field's search finds units `start..end` of the stored element.
    fn find(&self, token: u64, start: usize, end: usize) -> Result<(), ReadError> {
        let stored = self.stored.lock().unwrap().filter(|s| s.0 == token).ok_or(ReadError::Gone)?;
        let doc = self.doc.lock().unwrap();
        if doc.element != stored.1 || end > doc.text.len() {
            return Err(ReadError::Gone);
        }
        match *self.selecting.lock().unwrap() {
            Selecting::Refused => Err(ReadError::Failed("not found".into())),
            Selecting::RefusedAt(at) if at == start => Err(ReadError::Failed("not found".into())),
            _ => Ok(()),
        }
    }
}

fn context(text: &[u16], start: usize, end: usize) -> (Vec<u16>, Vec<u16>) {
    (text[start.saturating_sub(CONTEXT)..start].to_vec(), text[end..(end + CONTEXT).min(text.len())].to_vec())
}

impl Fields for World {
    fn focused(&self, limit: Duration) -> Result<Field, ReadError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let act = self.on_read.lock().unwrap().take();
        if let Some(act) = act {
            act(self);
        }
        self.read_limits.lock().unwrap().push(limit);
        let takes = match self.reads_hang.load(Ordering::SeqCst) {
            true => Some(HANG),
            false => self.next_read_takes.lock().unwrap().take(),
        };
        self.call(limit, takes)?;
        if self.late.load(Ordering::SeqCst) > 0 {
            self.late.fetch_sub(1, Ordering::SeqCst);
            return Err(ReadError::NoText);
        }
        let Some(mut field) = self.template.lock().unwrap().clone() else { return Err(ReadError::NoText) };
        if field.password {
            return Err(ReadError::Password);
        }
        let doc = self.doc.lock().unwrap();
        let (start, end) = doc.selection;
        field.token = self.tokens.fetch_add(1, Ordering::SeqCst) + 1;
        field.text = doc.text[start..end].to_vec();
        if self.blank_answers.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            field.text.clear();
        }
        (field.start, field.end) = (start, end);
        (field.before, field.after) = context(&doc.text, start, end);
        *self.stored.lock().unwrap() = Some((field.token, doc.element, (start, end)));
        Ok(field)
    }

    fn recheck(&self, token: u64, limit: Duration) -> Result<Recheck, ReadError> {
        self.call(limit, None)?;
        if self.rechecks_without_text.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            return Err(ReadError::NoText);
        }
        let stored = self.stored.lock().unwrap().filter(|s| s.0 == token).ok_or(ReadError::Gone)?;
        let doc = self.doc.lock().unwrap();
        let (start, end) = doc.selection;
        let (before, after) = context(&doc.text, start, end);
        Ok(Recheck {
            same_element: self.app_in_front() && doc.element == stored.1,
            ranges: 1,
            same_endpoints: (start, end) == stored.2,
            text: doc.text[start..end].to_vec(),
            before,
            after,
        })
    }

    fn document(&self, token: u64, limit: Duration) -> Result<Vec<u16>, ReadError> {
        let takes = match self.read_backs_hang.load(Ordering::SeqCst) {
            true => Some(HANG),
            false => self.next_read_back_takes.lock().unwrap().take().or(*self.read_backs_take.lock().unwrap()),
        };
        self.call(limit, takes)?;
        let stored = self.stored.lock().unwrap().filter(|s| s.0 == token).ok_or(ReadError::Gone)?;
        let doc = self.doc.lock().unwrap();
        if doc.element != stored.1 {
            return Err(ReadError::Gone);
        }
        Ok(doc.text.clone())
    }

    fn focused_is(&self, token: u64, limit: Duration) -> Result<bool, ReadError> {
        let takes = self.next_focus_check_takes.lock().unwrap().take();
        self.call(limit, takes)?;
        let stored = *self.stored.lock().unwrap();
        Ok(self.app_in_front() && stored.is_some_and(|s| s.0 == token && s.1 == self.doc.lock().unwrap().element))
    }

    fn select(&self, token: u64, start: usize, end: usize, limit: Duration) -> Result<(), ReadError> {
        self.call(limit, None)?;
        self.selections.lock().unwrap().push((start, end));
        self.find(token, start, end)?;
        let mut doc = self.doc.lock().unwrap();
        match *self.selecting.lock().unwrap() {
            Selecting::MovesBack => {}
            Selecting::ReportsLate(reads) => {
                *self.reported_late.lock().unwrap() = Some((doc.selection, reads));
                doc.selection = (start, end);
            }
            _ => doc.selection = (start, end),
        }
        Ok(())
    }

    fn placeable(&self, token: u64, start: usize, end: usize, limit: Duration) -> Result<(), ReadError> {
        self.call(limit, None)?;
        self.placings.lock().unwrap().push((start, end));
        self.find(token, start, end)
    }

    fn selection(&self, token: u64, limit: Duration) -> Result<(usize, usize), ReadError> {
        self.call(limit, None)?;
        let stored = self.stored.lock().unwrap().filter(|s| s.0 == token).ok_or(ReadError::Gone)?;
        let doc = self.doc.lock().unwrap();
        if doc.element != stored.1 {
            return Err(ReadError::Gone);
        }
        let mut late = self.reported_late.lock().unwrap();
        if let Some((reported, reads)) = late.as_mut()
            && *reads > 0
        {
            *reads -= 1;
            return Ok(*reported);
        }
        Ok(doc.selection)
    }
}

impl Desktop for World {
    fn foreground(&self) -> Option<WindowRef> {
        *self.foreground.lock().unwrap()
    }
    fn image_name(&self, pid: u32) -> Option<String> {
        (pid == self.app.pid).then(|| self.image.clone())
    }
    fn window_class(&self, _window: WindowRef) -> String {
        String::new()
    }
    fn elevated(&self, _pid: u32) -> bool {
        self.elevated.load(Ordering::SeqCst)
    }
    fn alive(&self, window: WindowRef) -> bool {
        window == self.app
    }
    fn window_state(&self, window: WindowRef) -> &'static str {
        if self.alive(window) { "visible" } else { "gone" }
    }
    fn bring_to_front(&self, window: WindowRef) -> Vec<(bool, Duration)> {
        self.focus_requests.fetch_add(1, Ordering::SeqCst);
        if self.refusing_focus.load(Ordering::SeqCst) {
            return vec![(false, Duration::ZERO)];
        }
        *self.foreground.lock().unwrap() = Some(window);
        if let Some(selection) = self.on_focus.lock().unwrap().take() {
            self.doc.lock().unwrap().selection = selection;
        }
        vec![(true, Duration::ZERO)]
    }
    fn release_modifiers(&self) {
        let act = self.on_release.lock().unwrap().take();
        if let Some(act) = act {
            act(self);
        }
    }
    fn send_ctrl(&self, key: Key) -> bool {
        self.keys.lock().unwrap().push(format!("Ctrl+{key:?}"));
        if self.copy_during_wait.swap(false, Ordering::SeqCst) {
            self.copy_keys.fetch_add(1, Ordering::SeqCst);
        }
        match key {
            Key::C | Key::Insert => {
                if self.acting.load(Ordering::SeqCst) == 0 {
                    self.copies_not_set_aside.fetch_add(1, Ordering::SeqCst);
                }
                if let Some(text) = self.copying.lock().unwrap().clone() {
                    let app = super::apps::display_name(&self.image);
                    match *self.copy_delay.lock().unwrap() {
                        None => self.clipboard.raw().copy_from(&app, &text),
                        Some(after) => {
                            let raw = self.clipboard.raw_arc();
                            std::thread::spawn(move || {
                                std::thread::sleep(after);
                                raw.copy_from(&app, &text);
                            });
                        }
                    }
                }
            }
            Key::V => {
                let n = self.pastes.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some((after, takes)) = *self.read_back_after_paste.lock().unwrap()
                    && after == n
                {
                    *self.next_read_back_takes.lock().unwrap() = Some(takes);
                }
                let lands = self.paste_lands.load(Ordering::SeqCst)
                    && self.pastes_left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
                if lands && let Some(text) = self.clipboard.raw().text() {
                    let mut doc = self.doc.lock().unwrap();
                    let (start, end) = doc.selection;
                    let pasted: Vec<u16> = text.replace("\r\n", "\n").encode_utf16().collect();
                    let len = pasted.len();
                    doc.text.splice(start..end, pasted);
                    doc.selection = (start + len, start + len);
                }
            }
        }
        true
    }
    fn caret(&self, _window: WindowRef) -> Option<PxRect> {
        self.caret.load(Ordering::SeqCst).then_some(PxRect { left: 300, top: 400, right: 302, bottom: 420 })
    }
    fn cursor(&self) -> Option<(i32, i32)> {
        Some((900, 500))
    }
    fn watch_copy_keys(&self) -> InputWatch {
        let copies = self.copy_keys.clone();
        let since = copies.load(Ordering::SeqCst);
        Box::new(move || copies.load(Ordering::SeqCst) != since)
    }
    fn acting(&self) -> Acting {
        struct Ends(Arc<AtomicUsize>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.actings.fetch_add(1, Ordering::SeqCst);
        self.acting.fetch_add(1, Ordering::SeqCst);
        Box::new(Ends(self.acting.clone()))
    }
}
