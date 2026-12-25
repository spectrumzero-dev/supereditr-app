//! The clipboard, through Wayland's data-control protocol, which reads and sets it without
//! SuperEditr having focus.
//!
//! Pasting a correction and the guarded copy each run as a [`Transaction`]: the user's clipboard is
//! put aside with every type it offers, SuperEditr's own content goes in, and the user's comes back
//! afterwards, unless something newer was copied meanwhile or a paste may still land. Wayland gives
//! the clipboard no number that changes with each copy, so before each write a transaction looks for
//! its own marker, and without it reads the clipboard again: a newer copy is put aside instead of
//! the older one. Reads are bounded in size and time, so an app that holds the clipboard but never
//! answers can't hang SuperEditr.
//!
//! Everything SuperEditr puts on the clipboard, a restore included, carries the password-manager
//! hint, so clipboard history (Omarchy's included) leaves it out.

use std::time::{Duration, Instant};

pub const SENSITIVE_HINT: &str = "x-kde-passwordManagerHint";

/// Offered with SuperEditr's own content, with a different id per transaction, so a transaction
/// can tell whether the clipboard is still its own.
const MARKER: &str = "application/x-supereditr-transaction;id=";

/// The text types SuperEditr offers, as `wl-copy` does.
const TEXT_TYPES: &[&str] = &["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];

/// The types the text of a copy is read from, best first.
const READ_TEXT_TYPES: &[&str] = &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING", "TEXT"];

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_types: usize,
    pub max_bytes_per_type: usize,
    pub max_bytes: usize,
    pub read_timeout: Duration,
    pub total_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_types: 32,
            max_bytes_per_type: 16 << 20,
            max_bytes: 32 << 20,
            read_timeout: Duration::from_millis(200),
            total_timeout: Duration::from_millis(600),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    #[error("the clipboard isn’t available: {0}")]
    Unavailable(String),
    #[error("the app holding the clipboard didn’t answer in time")]
    Timeout,
    #[error("the clipboard holds more than SuperEditr keeps aside")]
    TooLarge,
    /// Some of the clipboard's types couldn't be put aside, so it was left as it was.
    #[error("SuperEditr couldn’t put your clipboard aside ({}), so it left it alone", .0.join(", "))]
    CantKeep(Vec<String>),
    #[error("{0}")]
    Failed(String),
}

/// The clipboard as data-control sees it. [`Wayland`] is the real one; tests use a fake.
pub trait DataControl: Send + Sync {
    /// The types on offer, in the order offered; empty when the clipboard is empty.
    fn offers(&self) -> Result<Vec<String>, ClipboardError>;
    /// One type's data, at most `limit` bytes.
    fn read(&self, mime: &str, limit: usize, timeout: Duration) -> Result<Vec<u8>, ClipboardError>;
    /// Replaces the clipboard with exactly these types.
    fn offer(&self, items: Vec<(String, Vec<u8>)>) -> Result<(), ClipboardError>;
    fn clear(&self) -> Result<(), ClipboardError>;
}

/// The user's clipboard, put aside.
#[derive(Debug, Default)]
pub struct Snapshot {
    items: Vec<(String, Vec<u8>)>,
    /// Types that couldn't be kept (too many, too large, or the app didn't answer). A transaction
    /// doesn't start with any, since its restore would lose them.
    pub skipped: Vec<String>,
}

impl Snapshot {
    pub fn take(clipboard: &dyn DataControl, limits: &Limits) -> Result<Self, ClipboardError> {
        let started = Instant::now();
        let mut snapshot = Snapshot::default();
        let mut used = 0;
        for mime in clipboard.offers()? {
            if mime.starts_with(MARKER) || snapshot.items.iter().any(|(m, _)| *m == mime) {
                continue;
            }
            let left = limits.total_timeout.saturating_sub(started.elapsed());
            let room = limits.max_bytes_per_type.min(limits.max_bytes - used);
            if snapshot.items.len() >= limits.max_types || left.is_zero() || room == 0 {
                snapshot.skipped.push(mime);
                continue;
            }
            match clipboard.read(&mime, room, left.min(limits.read_timeout)) {
                Ok(data) => {
                    used += data.len();
                    snapshot.items.push((mime, data));
                }
                Err(_) => snapshot.skipped.push(mime),
            }
        }
        Ok(snapshot)
    }

    /// A snapshot that holds every type on offer, or an error naming those it couldn't keep.
    fn take_all(clipboard: &dyn DataControl, limits: &Limits) -> Result<Self, ClipboardError> {
        let snapshot = Self::take(clipboard, limits)?;
        if snapshot.skipped.is_empty() { Ok(snapshot) } else { Err(ClipboardError::CantKeep(snapshot.skipped)) }
    }

    #[cfg(test)]
    fn types(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|(mime, _)| mime.as_str())
    }
}

/// What a transaction's restore did.
#[derive(Debug, PartialEq, Eq)]
pub enum Restore {
    /// The user's clipboard is back, every type it had.
    Restored,
    /// Something newer was copied after SuperEditr's content, so the clipboard was left alone.
    Superseded,
    Failed(String),
}

/// SuperEditr's use of the clipboard, from putting the user's aside to giving it back.
pub struct Transaction<'a> {
    clipboard: &'a dyn DataControl,
    limits: Limits,
    before: Snapshot,
    /// `before` was copied after the transaction began.
    newer: bool,
    marker: String,
}

impl<'a> Transaction<'a> {
    /// Puts the user's clipboard aside. Fails, leaving the clipboard unchanged, unless every type
    /// can be put back.
    pub fn begin(clipboard: &'a dyn DataControl, limits: &Limits) -> Result<Self, ClipboardError> {
        let before = Snapshot::take_all(clipboard, limits)?;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            clipboard,
            limits: *limits,
            before,
            newer: false,
            marker: format!("{MARKER}{}-{id}", std::process::id()),
        })
    }

    /// Puts aside whatever the user copied since this transaction last read or wrote the clipboard,
    /// in place of what it had. Fails when it can't all be put back.
    fn keep_newer(&mut self) -> Result<(), ClipboardError> {
        if self.owned() {
            return Ok(());
        }
        // A copy made during a read can leave some types old and some new, so it's read until two
        // reads agree. An app may answer differently each time: the last read is then kept.
        for _ in 0..3 {
            let now = Snapshot::take_all(self.clipboard, &self.limits)?;
            if now.items == self.before.items {
                break;
            }
            self.before = now;
            self.newer = true;
        }
        Ok(())
    }

    /// Whether the user copied something since the transaction began, up to now. A clipboard that
    /// can't be read may hold a newer copy, so it counts as one.
    pub fn copied_meanwhile(&mut self) -> bool {
        self.keep_newer().is_err() || self.newer
    }

    /// Puts `text` on the clipboard, marked sensitive and as this transaction's, with `html` when
    /// given: the same text for a rich-text editor, which a plain-text one ignores. Anything newer
    /// the user copied is put aside first; when it can't be, nothing is written.
    pub fn put_text(&mut self, text: &str, html: Option<&str>) -> Result<(), ClipboardError> {
        self.keep_newer()?;
        let mut items = text_items(text);
        items.extend(html.map(|html| ("text/html".to_string(), html.as_bytes().to_vec())));
        items.push((self.marker.clone(), Vec::new()));
        self.clipboard.offer(items)
    }

    /// Puts only this transaction's marker on the clipboard, so a copy that follows shows as the
    /// marker going away.
    pub fn put_marker(&self) -> Result<(), ClipboardError> {
        self.clipboard.offer(vec![(SENSITIVE_HINT.into(), b"secret".to_vec()), (self.marker.clone(), Vec::new())])
    }

    /// Whether the clipboard still holds what this transaction put there.
    pub fn owned(&self) -> bool {
        self.clipboard.offers().is_ok_and(|offers| offers.contains(&self.marker))
    }

    /// Waits for something else to replace this transaction's content, as a copy in the target app
    /// does. False when nothing did within `timeout`.
    pub fn wait_for_copy(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        loop {
            if !self.owned() {
                return true;
            }
            if started.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The clipboard's text now.
    pub fn read_text(&self, limits: &Limits) -> Result<String, ClipboardError> {
        let offers = self.clipboard.offers()?;
        let mime = READ_TEXT_TYPES
            .iter()
            .find(|t| offers.iter().any(|o| o == *t))
            .ok_or_else(|| ClipboardError::Failed("the copy has no text".into()))?;
        let data = self.clipboard.read(mime, limits.max_bytes_per_type, limits.read_timeout)?;
        String::from_utf8(data).map_err(|_| ClipboardError::Failed("the copied text isn’t UTF-8".into()))
    }

    /// Gives the user's clipboard back, unless something newer than this transaction's content was
    /// copied.
    pub fn restore(self) -> Restore {
        if !self.owned() {
            return Restore::Superseded;
        }
        self.put_back()
    }

    /// Gives the user's clipboard back whatever it holds now: after a guarded copy, the target
    /// app's copy has replaced SuperEditr's marker, and it goes too.
    pub fn restore_after_copy(self) -> Restore {
        self.put_back()
    }

    /// Ends the transaction without giving the user's clipboard back: SuperEditr's content stays on
    /// the clipboard, and what was put aside is dropped. For a paste that may still land late, so it
    /// can't insert the user's old clipboard instead.
    pub fn leave(self) {}

    fn put_back(self) -> Restore {
        let result = if self.before.items.is_empty() {
            self.clipboard.clear()
        } else {
            let mut items = self.before.items;
            if !items.iter().any(|(mime, _)| mime == SENSITIVE_HINT) {
                items.push((SENSITIVE_HINT.into(), b"secret".to_vec()));
            }
            self.clipboard.offer(items)
        };
        match result {
            Ok(()) => Restore::Restored,
            Err(error) => Restore::Failed(error.to_string()),
        }
    }
}

/// `text` as every text type, with the sensitive hint.
fn text_items(text: &str) -> Vec<(String, Vec<u8>)> {
    let mut items: Vec<(String, Vec<u8>)> =
        TEXT_TYPES.iter().map(|mime| (mime.to_string(), text.as_bytes().to_vec())).collect();
    items.push((SENSITIVE_HINT.into(), b"secret".to_vec()));
    items
}

/// Puts `text` on the clipboard for the user to paste, marked sensitive.
pub fn copy_text(clipboard: &dyn DataControl, text: &str) -> Result<(), ClipboardError> {
    clipboard.offer(text_items(text))
}

/// The session's clipboard, through wl-clipboard-rs.
pub struct Wayland;

impl DataControl for Wayland {
    fn offers(&self) -> Result<Vec<String>, ClipboardError> {
        use wl_clipboard_rs::paste::{ClipboardType, Error, Seat, get_mime_types_ordered};
        match get_mime_types_ordered(ClipboardType::Regular, Seat::Unspecified) {
            Ok(types) => Ok(types),
            Err(Error::ClipboardEmpty | Error::NoMimeType) => Ok(Vec::new()),
            Err(error) => Err(ClipboardError::Unavailable(error.to_string())),
        }
    }

    fn read(&self, mime: &str, limit: usize, timeout: Duration) -> Result<Vec<u8>, ClipboardError> {
        use std::io::Read;
        use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents};
        let (send, receive) = std::sync::mpsc::channel();
        let mime = mime.to_string();
        // The read blocks until the owner writes. On a timeout the thread is left to finish (or
        // not) on its own, and its result is dropped.
        std::thread::spawn(move || {
            let result = get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Specific(&mime))
                .map_err(|error| ClipboardError::Failed(error.to_string()))
                .and_then(|(pipe, _)| {
                    let mut data = Vec::new();
                    pipe.take(limit as u64 + 1)
                        .read_to_end(&mut data)
                        .map_err(|error| ClipboardError::Failed(error.to_string()))?;
                    if data.len() > limit { Err(ClipboardError::TooLarge) } else { Ok(data) }
                });
            let _ = send.send(result);
        });
        receive.recv_timeout(timeout).map_err(|_| ClipboardError::Timeout)?
    }

    fn offer(&self, items: Vec<(String, Vec<u8>)>) -> Result<(), ClipboardError> {
        use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
        let sources = items
            .into_iter()
            .map(|(mime, data)| MimeSource { source: Source::Bytes(data.into()), mime_type: MimeType::Specific(mime) })
            .collect();
        let mut options = Options::new();
        options.omit_additional_text_mime_types(true);
        options.copy_multi(sources).map_err(|error| ClipboardError::Failed(error.to_string()))
    }

    fn clear(&self) -> Result<(), ClipboardError> {
        use wl_clipboard_rs::copy::{ClipboardType, Seat, clear};
        clear(ClipboardType::Regular, Seat::All).map_err(|error| ClipboardError::Failed(error.to_string()))
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// A point in SuperEditr's work, right after which a pretend user can act.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Moment {
        /// SuperEditr read one of the clipboard's types.
        Read,
        /// SuperEditr wrote the clipboard.
        Written,
        /// SuperEditr read the field that has focus, but doesn't have the answer yet.
        FieldRead,
        /// The app pasted.
        Pasted,
    }

    /// What the user does, and right after which of the moments still to come: the first is 1.
    type Act = (Moment, usize, Box<dyn FnOnce(&FakeClipboard) + Send>);

    /// A clipboard in memory. Reading a `slow` type never answers, and `offers_made` counts the
    /// offers.
    #[derive(Default)]
    pub struct FakeClipboard {
        pub items: Mutex<Vec<(String, Vec<u8>)>>,
        pub slow: Vec<String>,
        pub offers_made: Mutex<usize>,
        user: Mutex<Option<Act>>,
    }

    impl FakeClipboard {
        pub fn holding(items: &[(&str, &[u8])]) -> Self {
            Self {
                items: Mutex::new(items.iter().map(|(m, d)| (m.to_string(), d.to_vec())).collect()),
                ..Self::default()
            }
        }

        pub fn get(&self, mime: &str) -> Option<Vec<u8>> {
            self.items.lock().unwrap().iter().find(|(m, _)| m == mime).map(|(_, d)| d.clone())
        }

        pub fn types(&self) -> Vec<String> {
            self.items.lock().unwrap().iter().map(|(m, _)| m.clone()).collect()
        }

        /// Has the user act right after the `nth` `moment` from now.
        pub fn user_acts(&self, moment: Moment, nth: usize, act: impl FnOnce(&FakeClipboard) + Send + 'static) {
            *self.user.lock().unwrap() = Some((moment, nth, Box::new(act)));
        }

        /// Lets the user act, if this is the moment they wait for.
        pub fn reached(&self, moment: Moment) {
            let mut user = self.user.lock().unwrap();
            let Some((_, left, _)) = user.as_mut().filter(|(awaited, ..)| *awaited == moment) else { return };
            *left -= 1;
            if *left > 0 {
                return;
            }
            let act = user.take();
            drop(user);
            if let Some((_, _, act)) = act {
                act(self);
            }
        }

        /// Another app copies.
        pub fn copy_from_app(&self, text: &str) {
            *self.items.lock().unwrap() = vec![
                ("text/plain;charset=utf-8".into(), text.as_bytes().to_vec()),
                ("text/html".into(), b"<b>x</b>".to_vec()),
            ];
        }
    }

    impl DataControl for FakeClipboard {
        fn offers(&self) -> Result<Vec<String>, ClipboardError> {
            Ok(self.types())
        }

        fn read(&self, mime: &str, limit: usize, _timeout: Duration) -> Result<Vec<u8>, ClipboardError> {
            if self.slow.iter().any(|m| m == mime) {
                return Err(ClipboardError::Timeout);
            }
            let data = self.get(mime).ok_or_else(|| ClipboardError::Failed("no such type".into()))?;
            self.reached(Moment::Read);
            if data.len() > limit { Err(ClipboardError::TooLarge) } else { Ok(data) }
        }

        fn offer(&self, items: Vec<(String, Vec<u8>)>) -> Result<(), ClipboardError> {
            *self.items.lock().unwrap() = items;
            *self.offers_made.lock().unwrap() += 1;
            self.reached(Moment::Written);
            Ok(())
        }

        fn clear(&self) -> Result<(), ClipboardError> {
            self.items.lock().unwrap().clear();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeClipboard, Moment};
    use super::*;

    /// A copy from Chromium: plain text, HTML and Chromium's own types.
    fn chromium_copy() -> FakeClipboard {
        FakeClipboard::holding(&[
            ("text/plain;charset=utf-8", b"Brynlee's KPI notes"),
            ("text/html", b"<meta charset='utf-8'><b>Brynlee's</b> KPI notes"),
            ("chromium/x-source-url", b"https://quillpoint.example/okr"),
            ("chromium/x-internal-source-rfh-token", b"\x01\x02\x03"),
        ])
    }

    #[test]
    fn a_paste_puts_the_text_aside_and_restores_every_type() {
        let clipboard = chromium_copy();
        let before = clipboard.types();
        let mut transaction = Transaction::begin(&clipboard, &Limits::default()).unwrap();
        transaction.put_text("They’re going", None).unwrap();
        assert_eq!(clipboard.get("text/plain").unwrap(), "They’re going".as_bytes());
        assert_eq!(clipboard.get(SENSITIVE_HINT).unwrap(), b"secret", "history skips the correction");
        assert!(transaction.owned());
        assert_eq!(transaction.restore(), Restore::Restored);
        for mime in &before {
            assert_eq!(clipboard.get(mime), chromium_copy().get(mime), "{mime} comes back as it was");
        }
        assert_eq!(clipboard.get(SENSITIVE_HINT).unwrap(), b"secret", "history skips the restore too");
        assert!(!clipboard.types().iter().any(|m| m.starts_with(MARKER)));
    }

    #[test]
    fn a_newer_copy_is_never_overwritten_by_the_restore() {
        let clipboard = chromium_copy();
        let mut transaction = Transaction::begin(&clipboard, &Limits::default()).unwrap();
        transaction.put_text("They’re going", None).unwrap();
        clipboard.copy_from_app("Kyndal's newer copy");
        assert!(!transaction.owned());
        assert_eq!(transaction.restore(), Restore::Superseded);
        assert_eq!(clipboard.get("text/plain;charset=utf-8").unwrap(), b"Kyndal's newer copy");
    }

    #[test]
    fn a_copy_made_before_a_write_is_the_one_that_comes_back() {
        // Before the first write, and again before the next.
        let clipboard = chromium_copy();
        let mut transaction = Transaction::begin(&clipboard, &Limits::default()).unwrap();
        clipboard.copy_from_app("Kyndal's newer copy");
        transaction.put_text("They’re going", None).unwrap();
        clipboard.copy_from_app("Kyndal's newest copy");
        transaction.put_text("really", None).unwrap();
        assert_eq!(transaction.restore(), Restore::Restored);
        assert_eq!(clipboard.get("text/plain;charset=utf-8").unwrap(), b"Kyndal's newest copy");
        assert_eq!(clipboard.get("chromium/x-source-url"), None, "nothing of the older copy is left");
    }

    #[test]
    fn a_copy_made_while_the_clipboard_is_read_comes_back_whole() {
        // The user copies while the clipboard is read again before the write: after its text was
        // read, and before its HTML is.
        let clipboard =
            FakeClipboard::holding(&[("text/plain;charset=utf-8", b"Brynlee's KPI notes"), ("text/html", b"<i>y</i>")]);
        clipboard.user_acts(Moment::Read, 3, |clipboard| clipboard.copy_from_app("Kyndal's newer copy"));
        let mut transaction = Transaction::begin(&clipboard, &Limits::default()).unwrap();
        transaction.put_text("They’re going", None).unwrap();
        assert_eq!(transaction.restore(), Restore::Restored);
        assert_eq!(clipboard.get("text/plain;charset=utf-8").unwrap(), b"Kyndal's newer copy");
        assert_eq!(clipboard.get("text/html").unwrap(), b"<b>x</b>");
    }

    #[test]
    fn a_newer_copy_that_cant_be_put_aside_is_never_written_over() {
        let clipboard = chromium_copy();
        let limits = Limits { max_bytes_per_type: 64, ..Limits::default() };
        let mut transaction = Transaction::begin(&clipboard, &limits).unwrap();
        clipboard.offer(vec![("image/png".into(), vec![7; 65])]).unwrap();
        assert!(
            matches!(transaction.put_text("They’re going", None), Err(ClipboardError::CantKeep(types)) if types == ["image/png"])
        );
        assert_eq!(clipboard.get("image/png").unwrap(), [7; 65]);
    }

    #[test]
    fn an_empty_clipboard_is_empty_again_afterwards() {
        let clipboard = FakeClipboard::default();
        let mut transaction = Transaction::begin(&clipboard, &Limits::default()).unwrap();
        assert!(transaction.before.items.is_empty());
        transaction.put_text("They’re going", None).unwrap();
        assert_eq!(transaction.restore(), Restore::Restored);
        assert!(clipboard.types().is_empty());
    }

    #[test]
    fn a_type_that_doesnt_answer_or_is_too_big_is_skipped_not_waited_for() {
        let mut clipboard = chromium_copy();
        clipboard.slow = vec!["text/html".into()];
        let limits = Limits { max_bytes_per_type: 20, ..Limits::default() };
        let snapshot = Snapshot::take(&clipboard, &limits).unwrap();
        assert_eq!(snapshot.skipped, ["text/html", "chromium/x-source-url"]);
        assert_eq!(
            snapshot.types().collect::<Vec<_>>(),
            ["text/plain;charset=utf-8", "chromium/x-internal-source-rfh-token"]
        );

        let limits = Limits { max_types: 1, ..Limits::default() };
        assert_eq!(Snapshot::take(&chromium_copy(), &limits).unwrap().skipped.len(), 3);
    }

    #[test]
    fn a_guarded_copy_sees_the_apps_copy_and_then_restores() {
        let clipboard = chromium_copy();
        let limits = Limits::default();
        let transaction = Transaction::begin(&clipboard, &limits).unwrap();
        transaction.put_marker().unwrap();
        assert!(!transaction.wait_for_copy(Duration::from_millis(20)), "nothing copied yet");
        clipboard.copy_from_app("Their going too the store");
        assert!(transaction.wait_for_copy(Duration::from_millis(20)));
        assert_eq!(transaction.read_text(&limits).unwrap(), "Their going too the store");
        assert_eq!(transaction.restore_after_copy(), Restore::Restored);
        assert_eq!(clipboard.get("chromium/x-source-url").unwrap(), b"https://quillpoint.example/okr");
    }

    #[test]
    fn a_clipboard_that_cant_all_be_put_aside_is_left_alone() {
        let clipboard =
            FakeClipboard::holding(&[("image/png", &[7u8; 64][..]), ("text/plain;charset=utf-8", b"Kyndal")]);
        let limits = Limits { max_bytes_per_type: 32, ..Limits::default() };
        assert!(
            matches!(Transaction::begin(&clipboard, &limits), Err(ClipboardError::CantKeep(types)) if types == ["image/png"])
        );
        assert_eq!(clipboard.types(), ["image/png", "text/plain;charset=utf-8"]);
        assert_eq!(clipboard.get("image/png").unwrap(), [7; 64]);
    }

    #[test]
    fn text_put_for_pasting_by_hand_is_marked_sensitive() {
        let clipboard = FakeClipboard::default();
        copy_text(&clipboard, "Rhyan").unwrap();
        assert_eq!(clipboard.get("UTF8_STRING").unwrap(), b"Rhyan");
        assert!(clipboard.types().contains(&SENSITIVE_HINT.to_string()));
    }
}
