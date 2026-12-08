//! Windows: notices the user selecting text in the app in front, for automatic suggestions.
//!
//! While automatic suggestions are on, SuperEditr asks UI Automation to report every
//! text-selection change on the desktop (`UIA_Text_TextSelectionChangedEventId`). Each report says
//! only which process it came from, read from a cache UI Automation fills before calling, so the
//! callback makes no call to another app and can't be held up by one that isn't answering. It
//! passes the process to the watcher's thread, which keeps those from the app in front, sets aside
//! SuperEditr's own windows and its own copying and writing (`policy::selection_report_counts`),
//! and decides when the selection is finished (`selection_reports`), with what the keyboard hook
//! tells it about keys (`key`) and the mouse button and Shift as they are.
//!
//! The finished selection is then read as any automatic review reads: through UI Automation alone,
//! never by copying, and never in a password field (`capture`).
//!
//! A web page in a WebView2 window has its own process, so its reports don't come from the window
//! in front and are passed over: a selection there gets no automatic suggestion.

use crate::platform::WatchEvent;
use crate::platform::log_lines::SelectionReportsStarted;
use crate::platform::selection_reports::{Held, Key, Retry, Selections};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use supereditr_core::policy::selection_report_counts;

/// What the watcher's thread hears.
enum Message {
    /// UI Automation reported a selection change in this process (0 when it couldn't say which).
    Changed(i32),
    /// The user pressed a key into the app in front.
    Key(Key),
    /// Another app came to the front.
    Switched,
    /// Automatic suggestions were turned on or off.
    Watch(bool),
}

static MESSAGES: OnceLock<Sender<Message>> = OnceLock::new();
/// Whether automatic suggestions are on, so the keyboard hook sends nothing while they're off.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// How many of SuperEditr's own changes to another app's selection or text are under way (a
/// shortcut's read, which may copy, and a replacement), and when the last one ended.
static ACTING: Mutex<(usize, Option<Instant>)> = Mutex::new((0, None));
/// How long after SuperEditr changes an app's selection or text the app's reports of it may still
/// arrive. The watcher takes none of them for the user's.
const ECHO: Duration = Duration::from_millis(400);

/// One of SuperEditr's own changes to another app, while it lasts.
pub(super) struct Acting;

impl Acting {
    pub(super) fn begin() -> Self {
        crate::platform::lock(&ACTING).0 += 1;
        Self
    }

    /// For a read of the selection: only a shortcut's read may copy, which an app can report as a
    /// selection change. An automatic read only asks UI Automation, which changes nothing, so the
    /// user's own selection changes during and just after it still count.
    pub(super) fn for_read(allow_clipboard: bool) -> Option<Self> {
        allow_clipboard.then(Self::begin)
    }
}

impl Drop for Acting {
    fn drop(&mut self) {
        let mut acting = crate::platform::lock(&ACTING);
        acting.0 = acting.0.saturating_sub(1);
        acting.1 = Some(Instant::now());
    }
}

/// Whether SuperEditr is changing another app's selection or text, or did a moment ago.
fn acting() -> bool {
    let (running, ended) = *crate::platform::lock(&ACTING);
    running > 0 || ended.is_some_and(|at| at.elapsed() < ECHO)
}

fn send(message: Message) {
    if let Some(messages) = MESSAGES.get() {
        let _ = messages.send(message);
    }
}

/// Starts the selection watcher's thread: from now on, while [`watch_selections`] has it on, the
/// selections the user makes in the app in front become `on_event`'s events.
pub fn start_selection_watcher(on_event: impl Fn(WatchEvent) + Send + 'static) {
    let (sender, messages) = channel();
    if MESSAGES.set(sender.clone()).is_err() {
        return;
    }
    let started =
        std::thread::Builder::new().name("selection watcher".into()).spawn(move || run(&messages, &sender, &on_event));
    if started.is_err() {
        super::trace(format_args!("automatic: the selection watcher couldn't start"));
    }
}

/// Turns the selection watcher on or off: on while automatic suggestions are, so UI Automation
/// sends SuperEditr nothing when nothing would come of it.
pub fn watch_selections(on: bool) {
    if WATCHING.swap(on, Ordering::Relaxed) != on {
        send(Message::Watch(on));
    }
}

/// From the keyboard hook: the user pressed `key` into the app in front. Costs the hook a check
/// while automatic suggestions are off, and a message on a channel while they're on.
pub fn key(key: Key) {
    if WATCHING.load(Ordering::Relaxed) {
        send(Message::Key(key));
    }
}

/// Another app came to the front: a selection under way in the last one is forgotten.
pub fn switched() {
    if WATCHING.load(Ordering::Relaxed) {
        send(Message::Switched);
    }
}

/// What is held now: the primary mouse button and Shift.
fn held() -> Held {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
    // SAFETY: reads the keyboard state; no pointers.
    let shift = unsafe { GetAsyncKeyState(i32::from(VK_SHIFT.0)) } < 0;
    Held { button: super::mouse_button_down(), shift }
}

fn run(messages: &Receiver<Message>, sender: &Sender<Message>, on_event: &impl Fn(WatchEvent)) {
    let own = super::own_pid();
    let mut selections = Selections::default();
    let mut reports: Option<system::Reports> = None;
    let mut retry = Retry::default();
    loop {
        let wake = match (selections.check_at(Instant::now()), retry.at()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let message = match wake {
            Some(at) => match messages.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match messages.recv() {
                Ok(message) => Some(message),
                Err(_) => return,
            },
        };
        let watching = reports.is_some();
        match message {
            Some(Message::Watch(true)) if !watching && retry.at().is_none() => {
                reports = start_reports(sender, &mut retry);
            }
            Some(Message::Watch(false)) => {
                reports = None;
                retry.stop();
                selections.switched();
            }
            Some(Message::Switched) => selections.switched(),
            Some(Message::Key(key)) if watching && super::frontmost_pid() != Some(own) => {
                if let Some(event) = selections.key(key, Instant::now()) {
                    on_event(event);
                }
            }
            Some(Message::Changed(pid)) if watching => {
                let from = (pid != 0).then_some(pid);
                if selection_report_counts(from, super::frontmost_pid(), own, acting())
                    && let Some(event) = selections.changed(Instant::now(), held())
                {
                    on_event(event);
                }
            }
            _ => {}
        }
        if reports.is_none() && retry.due(Instant::now()) && WATCHING.load(Ordering::Relaxed) {
            reports = start_reports(sender, &mut retry);
        }
        if let Some(event) = selections.due(Instant::now(), held) {
            on_event(event);
        }
    }
}

/// Asks UI Automation to report selections. When it refuses, says why and when the watcher asks
/// again (`retry`), so a refusal as SuperEditr starts doesn't leave automatic suggestions off.
fn start_reports(sender: &Sender<Message>, retry: &mut Retry) -> Option<system::Reports> {
    let started = Instant::now();
    match system::Reports::start(sender.clone()) {
        Ok(reports) => {
            let took = started.elapsed();
            let refusals = retry.agreed();
            super::trace(format_args!("{}", SelectionReportsStarted { took, refusals }));
            Some(reports)
        }
        Err(why) => {
            let again_in = retry.refused(Instant::now());
            super::trace(format_args!(
                "automatic: UI Automation wouldn't report selections ({why}); asking again in {again_in:?}"
            ));
            None
        }
    }
}

mod system {
    use super::Message;
    use std::sync::mpsc::Sender;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::Accessibility::{
        AutomationElementMode_None, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
        IUIAutomationEventHandler, IUIAutomationEventHandler_Impl, TreeScope_Element, TreeScope_Subtree, UIA_EVENT_ID,
        UIA_ProcessIdPropertyId, UIA_Text_TextSelectionChangedEventId,
    };
    use windows::core::{Interface, Ref, implement};

    /// The longest any call UI Automation makes for the watcher waits on another app.
    const TIMEOUT_MS: u32 = 2_000;

    /// UI Automation's callback: passes on the process each report came from.
    #[implement(IUIAutomationEventHandler)]
    struct Handler {
        messages: Sender<Message>,
    }

    impl IUIAutomationEventHandler_Impl for Handler_Impl {
        fn HandleAutomationEvent(
            &self,
            sender: Ref<IUIAutomationElement>,
            _event: UIA_EVENT_ID,
        ) -> windows::core::Result<()> {
            // SAFETY: reads the cached process of the element UI Automation passed, which it keeps
            // alive for the call; a cached property makes no call to the app.
            let pid = sender.as_ref().and_then(|element| unsafe { element.CachedProcessId() }.ok()).unwrap_or(0);
            let _ = self.messages.send(Message::Changed(pid));
            Ok(())
        }
    }

    thread_local! {
        /// This thread has joined COM's multithreaded apartment. It stays in it until it ends.
        static JOINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Joins the watcher's thread to COM's multithreaded apartment, once: each ask after a refusal
    /// would otherwise join again, a join COM counts and never sees undone.
    fn join_com() -> windows::core::Result<()> {
        if JOINED.get() {
            return Ok(());
        }
        // SAFETY: no pointers; the thread joins the multithreaded apartment.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        JOINED.set(true);
        Ok(())
    }

    /// UI Automation reporting selection changes, until dropped. Made and dropped on the watcher's
    /// thread, which is in the multithreaded apartment, so dropping it never waits on a callback's
    /// thread.
    pub struct Reports {
        automation: IUIAutomation,
        root: IUIAutomationElement,
        handler: IUIAutomationEventHandler,
    }

    impl Reports {
        /// Registers for selection reports, or says which step failed and how.
        pub fn start(messages: Sender<Message>) -> Result<Self, String> {
            let step = |what: &'static str| move |error: windows::core::Error| format!("{what}: {error}");
            join_com().map_err(step("joining COM"))?;
            // SAFETY: COM calls on the watcher's own thread, which has joined the multithreaded
            // apartment; the objects made are reference-counted.
            unsafe {
                let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                    .map_err(step("creating the UI Automation client"))?;
                if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
                    let _ = timeouts.SetConnectionTimeout(TIMEOUT_MS);
                    let _ = timeouts.SetTransactionTimeout(TIMEOUT_MS);
                }
                let root = automation.GetRootElement().map_err(step("finding the desktop"))?;
                // Each report carries its element's process and nothing else, and no connection to
                // the element: the callback never calls into the app.
                let cache = automation.CreateCacheRequest().map_err(step("making the cache request"))?;
                cache.AddProperty(UIA_ProcessIdPropertyId).map_err(step("caching the process"))?;
                cache.SetTreeScope(TreeScope_Element).map_err(step("caching the process"))?;
                cache.SetAutomationElementMode(AutomationElementMode_None).map_err(step("caching the process"))?;
                let handler: IUIAutomationEventHandler = Handler { messages }.into();
                automation
                    .AddAutomationEventHandler(
                        UIA_Text_TextSelectionChangedEventId,
                        &root,
                        TreeScope_Subtree,
                        &cache,
                        &handler,
                    )
                    .map_err(step("adding the handler"))?;
                Ok(Reports { automation, root, handler })
            }
        }
    }

    impl Drop for Reports {
        fn drop(&mut self) {
            // SAFETY: removes the handler added in `start`, on the same thread.
            let _ = unsafe {
                self.automation.RemoveAutomationEventHandler(
                    UIA_Text_TextSelectionChangedEventId,
                    &self.root,
                    &self.handler,
                )
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_read_that_may_copy_sets_selection_reports_aside() {
        // An automatic read: the user's selection changes meanwhile, and just after, still count.
        drop(Acting::for_read(false));
        assert!(!acting());
        // A shortcut's read, which may copy.
        let read = Acting::for_read(true);
        assert!(acting());
        drop(read);
        assert!(acting(), "an app's late report of the copy is set aside too");
    }
}
