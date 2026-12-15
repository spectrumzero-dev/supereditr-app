//! UI Automation, on a worker thread of its own.
//!
//! One thread in COM's multithreaded apartment owns every UI Automation object; none leaves it.
//! Callers send it a job with a deadline and get plain data back:
//!
//! - UI Automation's own `ConnectionTimeout` and `TransactionTimeout` are set to 2 s, so a hung app
//!   fails a call instead of blocking it (one call can still take about four times that, one wait
//!   per process hop).
//! - A caller waits only until its deadline. A job still queued when its deadline passes is never
//!   run, so a late selection change can't happen after its review ended.
//! - One job runs at a time. A worker still inside a call past its deadline is wedged: it refuses
//!   new work until the call returns. One wedged for longer than UI Automation's timeouts allow is
//!   replaced, a few times at most, after which UI Automation is reported unavailable.
//!
//! [`Worker`] is generic over the state its thread owns, so it can be tested with a fake that
//! hangs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use supereditr_core::rich;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The answer didn't come by the deadline.
    Timeout,
    /// The worker is still inside an earlier call.
    Wedged,
    /// UI Automation couldn't start, or kept hanging.
    Unavailable,
}

type Job<C> = Box<dyn FnOnce(&mut C) + Send>;

struct Thread<C> {
    jobs: Sender<Job<C>>,
    /// When the call it's running began; None while idle.
    busy: Arc<Mutex<Option<Instant>>>,
}

pub struct Worker<C: 'static> {
    make: Arc<dyn Fn() -> Option<C> + Send + Sync>,
    thread: Mutex<Option<Thread<C>>>,
    replaced: Mutex<u32>,
    /// One call at a time.
    calls: Mutex<()>,
    generation: AtomicU64,
    /// A call running longer than this is taken to be stuck, and its thread is replaced.
    stuck_after: Duration,
    max_replacements: u32,
}

impl<C: 'static> Worker<C> {
    /// `make` builds the thread's state on the thread itself.
    pub fn new(make: impl Fn() -> Option<C> + Send + Sync + 'static, stuck_after: Duration) -> Self {
        Worker {
            make: Arc::new(make),
            thread: Mutex::new(None),
            replaced: Mutex::new(0),
            calls: Mutex::new(()),
            generation: AtomicU64::new(0),
            stuck_after,
            max_replacements: 3,
        }
    }

    fn spawn(&self) -> Thread<C> {
        let (jobs, inbox): (Sender<Job<C>>, Receiver<Job<C>>) = channel();
        let busy = Arc::new(Mutex::new(None));
        let make = self.make.clone();
        let running = busy.clone();
        let _ = std::thread::Builder::new().name("ui automation".into()).spawn(move || {
            let Some(mut state) = make() else { return };
            for job in inbox {
                *running.lock().unwrap() = Some(Instant::now());
                job(&mut state);
                *running.lock().unwrap() = None;
            }
        });
        Thread { jobs, busy }
    }

    /// The number of the latest call, which a caller can keep to know whether it's still current.
    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Runs `job` on the worker and waits up to `limit` for its answer.
    pub fn call<R: Send + 'static>(
        &self,
        limit: Duration,
        job: impl FnOnce(&mut C, u64) -> R + Send + 'static,
    ) -> Result<R, CallError> {
        let _one = crate::platform::lock(&self.calls);
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let deadline = Instant::now() + limit;
        let (jobs, busy) = {
            let mut thread = self.thread.lock().unwrap();
            if let Some(current) = thread.as_ref() {
                let since = *current.busy.lock().unwrap();
                match since {
                    Some(at) if at.elapsed() < self.stuck_after => return Err(CallError::Wedged),
                    Some(_) => {
                        let mut replaced = self.replaced.lock().unwrap();
                        if *replaced >= self.max_replacements {
                            return Err(CallError::Unavailable);
                        }
                        *replaced += 1;
                        // The stuck thread finishes its call and then exits: its queue is closed.
                        *thread = None;
                    }
                    None => {}
                }
            }
            let current = thread.get_or_insert_with(|| self.spawn());
            (current.jobs.clone(), current.busy.clone())
        };
        let (answer, answers) = channel();
        let queued = jobs.send(Box::new(move |state: &mut C| {
            // Too late: whoever asked has stopped waiting, and must not be surprised by a side effect.
            if Instant::now() >= deadline {
                return;
            }
            let result = job(state, generation);
            // Idle before answering, so a call made as soon as this one returns isn't refused as Wedged.
            *busy.lock().unwrap() = None;
            let _ = answer.send(result);
        }));
        if queued.is_err() {
            *self.thread.lock().unwrap() = None;
            return Err(CallError::Unavailable);
        }
        match answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => Ok(result),
            Err(RecvTimeoutError::Timeout) => Err(CallError::Timeout),
            // The job was dropped: too late to run, or the thread couldn't start.
            Err(RecvTimeoutError::Disconnected) => {
                if Instant::now() >= deadline {
                    Err(CallError::Timeout)
                } else {
                    *self.thread.lock().unwrap() = None;
                    Err(CallError::Unavailable)
                }
            }
        }
    }
}

/// A screen rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PxRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PxRect {
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}

/// What a read of the focused element found. Text is UTF-16, as UI Automation counts it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Field {
    /// Which stored element and range on the worker this read belongs to.
    pub token: u64,
    pub pid: u32,
    pub control_type: i32,
    /// The field's UI Automation runtime ID, which tells it apart from the other elements alive in
    /// its window. Windows can give it to another element once this one is destroyed, so it says
    /// "the same field" only together with the window and the selection. Empty when unavailable.
    pub runtime_id: Vec<i32>,
    /// The top-level window the field sits in: its own native window, or its nearest parent's,
    /// walked up to the root. None when no element on the way has a window.
    pub root_window: Option<isize>,
    pub class: String,
    pub framework: String,
    pub name: String,
    /// The element or one of its parents is a password field.
    pub password: bool,
    /// The selection's `IsReadOnly`: `Some(false)` only when UI Automation said false. Mixed, not
    /// supported or a timed-out answer (which comes back as success with no boolean) are `None`.
    pub read_only: Option<bool>,
    /// An input method is composing text in the field.
    pub composition: bool,
    /// How many separate ranges are selected.
    pub ranges: usize,
    pub text: Vec<u16>,
    /// The selection's offsets in the document.
    pub start: usize,
    pub end: usize,
    /// Up to `CONTEXT` units of text on either side of the selection.
    pub before: Vec<u16>,
    pub after: Vec<u16>,
    pub bounds: Option<PxRect>,
    pub element_bounds: Option<PxRect>,
    /// What is formatted how in `text`, for a web field whose elements read as `text` exactly
    /// ([`super::formatting`]): headings, lists, quotes, links, bold, italics and code.
    pub rich: Option<rich::Node>,
    /// Where each stretch of `text` is held: characters of the text of one leaf element, numbered
    /// in order. A proofread applied in place finds the words it changes by them.
    pub runs: Vec<rich::Run>,
    /// The walk stopped early or found formatting that couldn't be matched to `text`.
    /// Pasting plain text could lose it.
    pub formatting_unread: bool,
}

/// Units of text kept on each side of a selection, to tell two identical sentences apart.
pub const CONTEXT: usize = 40;

/// The selection now, compared with a stored read.
#[derive(Debug, Clone, PartialEq)]
pub struct Recheck {
    /// The focused element is the stored one (`CompareElements`).
    pub same_element: bool,
    pub ranges: usize,
    /// Both ends of the selection equal the stored range's (`CompareEndpoints`).
    pub same_endpoints: bool,
    pub text: Vec<u16>,
    pub before: Vec<u16>,
    pub after: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The focused element is a password field, or inside one.
    Password,
    /// The focused element has no text SuperEditr can read: no element with a TextPattern, or one
    /// that hasn't reported its selection yet.
    NoText,
    /// The stored element isn't focused any more, or its read has been replaced.
    Gone,
    Call(CallError),
    Failed(String),
}

impl From<CallError> for ReadError {
    fn from(error: CallError) -> Self {
        ReadError::Call(error)
    }
}

/// A call that takes this long gets a capture.log line of its own.
const SLOW_CALL: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 100 });

/// The UI Automation calls one step of a capture or a replacement made, timed for capture.log, so
/// a slow app can be told from one that's stuck: a slow app's call answers late, a stuck app's call
/// times out and the calls after it find the worker still waiting. Each slow call is written as it
/// ends, and [`Calls`]'s `Display` sums the step up. Durations, counts and outcomes only: no text.
pub struct Calls {
    /// The app and the step, such as `chrome.exe: reading the focused field`.
    step: String,
    started: Instant,
    count: usize,
    slowest: Duration,
    /// Calls that got no answer within their limit.
    timed_out: usize,
    /// Calls refused because the worker was still inside an earlier call.
    busy: usize,
}

impl Calls {
    pub fn new(app: &str, step: &str) -> Self {
        Calls {
            step: format!("{app}: {step}"),
            started: Instant::now(),
            count: 0,
            slowest: Duration::ZERO,
            timed_out: 0,
            busy: 0,
        }
    }

    /// Makes one call, timing it.
    pub fn time<T>(&mut self, call: impl FnOnce() -> Result<T, ReadError>) -> Result<T, ReadError> {
        let at = Instant::now();
        let result = call();
        let took = at.elapsed();
        self.count += 1;
        self.slowest = self.slowest.max(took);
        match &result {
            Err(ReadError::Call(CallError::Timeout)) => self.timed_out += 1,
            Err(ReadError::Call(CallError::Wedged)) => self.busy += 1,
            _ => {}
        }
        // A call refused while the worker is busy returns at once, and a step polling then would
        // write a line every few milliseconds: those are only counted.
        if took >= SLOW_CALL || matches!(result, Err(ReadError::Call(CallError::Timeout))) {
            super::trace(format_args!(
                "{}: UI Automation call {} took {took:?} ({})",
                self.step,
                self.count,
                outcome(&result)
            ));
        }
        result
    }
}

impl std::fmt::Display for Calls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} UI Automation calls in {:?}, the slowest {:?}; {} timed out, {} found UI Automation still waiting on an earlier call",
            self.step,
            self.count,
            self.started.elapsed(),
            self.slowest,
            self.timed_out,
            self.busy
        )
    }
}

/// How a call ended, in a word or two.
fn outcome<T>(result: &Result<T, ReadError>) -> &'static str {
    match result {
        Ok(_) => "answered",
        Err(error) => error.summary(),
    }
}

impl ReadError {
    /// The error in a word or two, for capture.log.
    pub fn summary(&self) -> &'static str {
        match self {
            ReadError::Password => "a password field",
            ReadError::NoText => "no text",
            ReadError::Gone => "the element is gone",
            ReadError::Call(CallError::Timeout) => "timed out",
            ReadError::Call(CallError::Wedged) => "still waiting on an earlier call",
            ReadError::Call(CallError::Unavailable) => "UI Automation unavailable",
            ReadError::Failed(_) => "failed",
        }
    }
}

/// What the capture and replace chains ask of UI Automation.
pub trait Fields: Send + Sync {
    /// One read of the focused element and its selection, stored under a new token.
    fn focused(&self, limit: Duration) -> Result<Field, ReadError>;
    /// The selection now, against the stored read `token`.
    fn recheck(&self, token: u64, limit: Duration) -> Result<Recheck, ReadError>;
    /// The whole text of the focused element, read through a freshly fetched element that must
    /// compare equal to the stored one: a Win32 edit control's stored element keeps returning its
    /// old text after a paste of the same length.
    fn document(&self, token: u64, limit: Duration) -> Result<Vec<u16>, ReadError>;
    /// Whether the stored element has keyboard focus again.
    fn focused_is(&self, token: u64, limit: Duration) -> Result<bool, ReadError>;
    /// Selects units `start..end` of the stored element's document, found by its own search for
    /// the text there, so the selection is where UI Automation counts those units to be.
    fn select(&self, token: u64, start: usize, end: usize, limit: Duration) -> Result<(), ReadError>;
    /// Whether [`Fields::select`] would find units `start..end` now, without selecting them.
    fn placeable(&self, token: u64, start: usize, end: usize, limit: Duration) -> Result<(), ReadError>;
    /// The stored element's selection now, as units of its document, when one range is selected.
    fn selection(&self, token: u64, limit: Duration) -> Result<(usize, usize), ReadError>;
}

/// How many times `wanted` occurs in `whole` before `start`, as a search from the start that goes
/// on past each match finds them, when the next match it finds is at `start`. None when it isn't:
/// a search would never stop there. Offsets are UTF-16 units.
pub fn earlier_matches(whole: &[u16], wanted: &[u16], start: usize) -> Option<usize> {
    if wanted.is_empty() {
        return None;
    }
    let mut from = 0;
    let mut count = 0;
    while let Some(at) = whole.get(from..)?.windows(wanted.len()).position(|w| w == wanted) {
        let at = from + at;
        if at == start {
            return Some(count);
        }
        if at > start {
            return None;
        }
        count += 1;
        from = at + wanted.len();
    }
    None
}

/// Moves an endpoint to `target`, a UTF-16 offset into the field's text, with `by(n)`, which moves
/// it `n` characters and says how many it moved, reading where it is with `at`. Chromium's
/// characters aren't its text's: a step can pass a list's bullet, a list item's number or an emoji
/// of several units, or stop short of a line break. Each try moves by how far the endpoint still
/// is, in units, as if a step were one. Once tries have rested both short of the target and past
/// it, the next stays between the nearest of each, halving the gap whenever a try didn't, so
/// steps of several units can't send it back and forth over the target. False when a try moves
/// it nowhere, when no step rests at the target (the nearest on each side are one step apart, as
/// on either side of a bullet), or it isn't there after [`MAX_STEPS`] tries.
pub fn step_to(target: usize, mut at: impl FnMut() -> Option<usize>, mut by: impl FnMut(i32) -> Option<i32>) -> bool {
    let target = target as i64;
    // Steps moved so far, and the nearest steps known to rest short of the target and past it.
    let mut steps: i64 = 0;
    let (mut short, mut past): (Option<i64>, Option<i64>) = (None, None);
    let mut gap = None;
    for _ in 0..MAX_STEPS {
        let Some(now) = at() else { return false };
        let now = now as i64;
        if now == target {
            return true;
        }
        if now < target {
            short = Some(short.map_or(steps, |s| s.max(steps)));
        } else {
            past = Some(past.map_or(steps, |p| p.min(steps)));
        }
        let guess = steps + (target - now);
        let next = match (short, past) {
            (Some(short), Some(past)) => {
                let width = past - short;
                if width <= 1 {
                    return false;
                }
                let halved = gap.is_none_or(|before| width * 2 <= before);
                gap = Some(width);
                if halved && short < guess && guess < past { guess } else { short + width / 2 }
            }
            _ => guess,
        };
        let Ok(distance) = i32::try_from(next - steps) else { return false };
        let Some(moved) = by(distance).filter(|moved| *moved != 0) else { return false };
        steps += i64::from(moved);
    }
    at() == Some(target as usize)
}

/// How many tries [`step_to`] makes: enough to halve, every second try, a gap of tens of thousands of
/// steps.
const MAX_STEPS: usize = 32;

/// The worker's state on Windows.
pub mod system {
    use super::super::formatting::{self, Content, Element, Leaf, Style};
    use super::{CONTEXT, CallError, Field, Fields, PxRect, ReadError, Recheck, Worker, earlier_matches, step_to};
    use std::time::{Duration, Instant};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::Win32::System::Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound};
    use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
    use windows::core::{BSTR, Interface};

    /// UI Automation's per-hop timeouts.
    const TIMEOUT_MS: u32 = 2000;
    /// How far up from the focused element to look for the editor holding the text: Chromium and
    /// Electron often report a part of the field as focused.
    const PARENTS: usize = 10;
    /// How far up from the field to look for an element with a window of its own.
    const ROOT_PARENTS: usize = 40;
    /// The longest document read whole.
    const MAX_TEXT: i32 = 4_000_000;
    /// Bound the walk even when a page has a very large tree.
    const FORMATTING_ELEMENTS: usize = 600;
    /// The most matches of the words to fix a search passes before reaching theirs.
    const MAX_SEARCHES: usize = 200;

    struct Stored {
        token: u64,
        focused: IUIAutomationElement,
        editor: IUIAutomationElement,
        range: IUIAutomationTextRange,
    }

    pub struct Uia {
        automation: IUIAutomation,
        walker: Option<IUIAutomationTreeWalker>,
        /// Every element, for a web field's formatting: Chromium leaves a paragraph's text out of
        /// the control view.
        raw_walker: Option<IUIAutomationTreeWalker>,
        stored: Option<Stored>,
    }

    /// What reading a field's formatting may still spend.
    struct Budget {
        until: Instant,
        elements: usize,
    }

    impl Budget {
        fn spend(&mut self) -> Option<()> {
            self.elements = self.elements.checked_sub(1)?;
            (Instant::now() < self.until).then_some(())
        }
    }

    /// The text a VT_BSTR variant holds.
    fn variant_text(value: &VARIANT) -> Option<String> {
        // SAFETY: a VT_BSTR variant holds a BSTR in `bstrVal`, which lives as long as the variant.
        (value.vt() == VT_BSTR).then(|| unsafe { value.Anonymous.Anonymous.Anonymous.bstrVal.display().to_string() })
    }

    impl Uia {
        fn new() -> Option<Self> {
            // SAFETY: runs on the worker's own thread, which joins the multithreaded apartment
            // before making any COM object; the objects made are reference-counted and stay on it.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
                let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
                if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
                    let _ = timeouts.SetConnectionTimeout(TIMEOUT_MS);
                    let _ = timeouts.SetTransactionTimeout(TIMEOUT_MS);
                }
                let walker = automation.ControlViewWalker().ok();
                let raw_walker = automation.RawViewWalker().ok();
                Some(Uia { automation, walker, raw_walker, stored: None })
            }
        }

        fn parent(&self, element: &IUIAutomationElement) -> Option<IUIAutomationElement> {
            // SAFETY: COM calls on live, reference-counted interfaces, on the thread that owns them.
            unsafe { self.walker.as_ref()?.GetParentElement(element).ok() }
        }

        /// The focused element or its nearest parent, in the same process, with a TextPattern.
        fn editor(&self, focused: &IUIAutomationElement) -> Option<(IUIAutomationElement, IUIAutomationTextPattern)> {
            // SAFETY: COM calls on live, reference-counted interfaces, on the thread that owns them.
            let pid = unsafe { focused.CurrentProcessId() }.unwrap_or(0);
            let mut current = Some(focused.clone());
            for _ in 0..PARENTS {
                let element = current.take()?;
                // SAFETY: as above.
                if let Ok(pattern) =
                    unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
                {
                    return Some((element, pattern));
                }
                // SAFETY: as above.
                current = self.parent(&element).filter(|p| unsafe { p.CurrentProcessId() }.unwrap_or(-1) == pid);
            }
            None
        }

        /// Whether the element or a parent in its process says it's a password field.
        fn password(&self, focused: &IUIAutomationElement) -> bool {
            // SAFETY: COM calls on live, reference-counted interfaces, on the thread that owns them.
            let pid = unsafe { focused.CurrentProcessId() }.unwrap_or(0);
            let mut current = Some(focused.clone());
            for _ in 0..PARENTS {
                let Some(element) = current.take() else { return false };
                // SAFETY: as above.
                if unsafe { element.CurrentIsPassword() }.is_ok_and(|b| b.as_bool()) {
                    return true;
                }
                // SAFETY: as above.
                current = self.parent(&element).filter(|p| unsafe { p.CurrentProcessId() }.unwrap_or(-1) == pid);
            }
            false
        }

        fn read_only(&self, range: &IUIAutomationTextRange) -> Option<bool> {
            // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
            let value = unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }.ok()?;
            // Anything but a boolean (mixed, not supported, or a timed-out call that reports
            // success) is unknown, never "not read-only".
            bool::try_from(&value).ok()
        }

        fn composing(&self, focused: &IUIAutomationElement, editor: &IUIAutomationElement) -> bool {
            // SAFETY: COM calls on live, reference-counted interfaces, on the thread that owns them.
            [focused, editor].into_iter().any(|element| unsafe {
                element
                    .GetCurrentPatternAs::<IUIAutomationTextEditPattern>(UIA_TextEditPatternId)
                    .and_then(|pattern| pattern.GetActiveComposition())
                    .and_then(|range| range.GetText(16))
                    .is_ok_and(|text| !text.is_empty())
            })
        }

        fn root_window(&self, element: &IUIAutomationElement) -> Option<isize> {
            let mut current = Some(element.clone());
            for _ in 0..ROOT_PARENTS {
                let element = current.take()?;
                // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
                if let Ok(hwnd) = unsafe { element.CurrentNativeWindowHandle() }
                    && !hwnd.is_invalid()
                {
                    // SAFETY: takes its arguments by value; a stale handle gives null.
                    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
                    return (!root.is_invalid()).then_some(root.0 as isize);
                }
                current = self.parent(&element);
            }
            None
        }

        fn runtime_id(&self, element: &IUIAutomationElement) -> Vec<i32> {
            // SAFETY: the caller owns the returned array, a one-dimensional array of 32-bit integers,
            // so each element fits `id`; it's checked for null and destroyed once, after its last use.
            unsafe {
                let Ok(array) = element.GetRuntimeId() else { return Vec::new() };
                if array.is_null() {
                    return Vec::new();
                }
                let mut ids = Vec::new();
                if let (Ok(low), Ok(high)) = (SafeArrayGetLBound(array, 1), SafeArrayGetUBound(array, 1)) {
                    for index in low..=high {
                        let mut id = 0i32;
                        if SafeArrayGetElement(array, &index, (&mut id as *mut i32).cast()).is_ok() {
                            ids.push(id);
                        }
                    }
                }
                let _ = SafeArrayDestroy(array);
                ids
            }
        }

        fn first_rect(&self, range: &IUIAutomationTextRange) -> Option<PxRect> {
            // SAFETY: the caller owns both arrays: only the `n` RECTs in `rects` are read, it's freed
            // once with CoTaskMemFree, and `array` is checked for null and destroyed once.
            unsafe {
                let array = range.GetBoundingRectangles().ok()?;
                if array.is_null() {
                    return None;
                }
                let mut rects = std::ptr::null_mut();
                let n = self.automation.SafeArrayToRectNativeArray(array, &mut rects).unwrap_or(0);
                let mut union: Option<PxRect> = None;
                for i in 0..n.max(0) as usize {
                    let r = *rects.add(i);
                    let r = PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
                    if r.is_empty() {
                        continue;
                    }
                    // The first line, widened by the lines below it.
                    union = Some(match union {
                        None => r,
                        Some(u) => PxRect { left: u.left.min(r.left), right: u.right.max(r.right), ..u },
                    });
                }
                if !rects.is_null() {
                    CoTaskMemFree(Some(rects as *const _));
                }
                let _ = SafeArrayDestroy(array);
                union
            }
        }

        fn focused_element(&self) -> Result<IUIAutomationElement, ReadError> {
            // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
            unsafe { self.automation.GetFocusedElement() }.map_err(|e| ReadError::Failed(format!("{:#x}", e.code().0)))
        }

        fn same(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
            // SAFETY: a COM call on live, reference-counted interfaces, on the thread that owns them.
            unsafe { self.automation.CompareElements(a, b) }.is_ok_and(|same| same.as_bool())
        }

        fn read(&mut self, token: u64, formatting_until: Instant) -> Result<Field, ReadError> {
            let focused = self.focused_element()?;
            let password = self.password(&focused);
            if password {
                return Err(ReadError::Password);
            }
            let (editor, pattern) = self.editor(&focused).ok_or(ReadError::NoText)?;
            // SAFETY: here and below, COM calls on live, reference-counted interfaces, on the thread
            // that owns them.
            let selection = unsafe { pattern.GetSelection() }.map_err(|_| ReadError::NoText)?;
            let ranges = unsafe { selection.Length() }.unwrap_or(0).max(0) as usize;
            // Firefox reports the page document, with no selection, for a field that was focused
            // before SuperEditr first asked.
            if ranges == 0 {
                return Err(ReadError::NoText);
            }
            let range = unsafe { selection.GetElement(0) }.map_err(|_| ReadError::NoText)?;
            let text = text_of(&range).ok_or(ReadError::NoText)?;
            let document = unsafe { pattern.DocumentRange() }.map_err(|_| ReadError::NoText)?;
            let (start, end) = offsets(&document, &range).ok_or(ReadError::NoText)?;
            let whole = text_of(&document).ok_or(ReadError::NoText)?;
            let (before, after) = context(&whole, start, end);
            let element = |e: &IUIAutomationElement| unsafe {
                (
                    e.CurrentControlType().map(|c| c.0).unwrap_or(0),
                    e.CurrentClassName().map(|s| s.display().to_string()).unwrap_or_default(),
                    e.CurrentFrameworkId().map(|s| s.display().to_string()).unwrap_or_default(),
                    e.CurrentName().map(|s| s.display().to_string()).unwrap_or_default(),
                )
            };
            let (control_type, class, framework, name) = element(&focused);
            // A web field's formatting, which a fix keeps: read only where the selection has text.
            let (read, formatting_unread) = match framework.eq_ignore_ascii_case("Chrome") && !text.is_empty() {
                true => self.formatting(&pattern, &editor, &range, &String::from_utf16_lossy(&text), formatting_until),
                false => (None, false),
            };
            let (rich, runs) = read.map_or((None, Vec::new()), |read| (Some(read.root), read.runs));
            let field = Field {
                token,
                pid: unsafe { focused.CurrentProcessId() }.unwrap_or(0) as u32,
                control_type,
                runtime_id: self.runtime_id(&editor),
                root_window: self.root_window(&editor),
                class,
                framework,
                name,
                password,
                read_only: self.read_only(&range),
                composition: self.composing(&focused, &editor),
                ranges,
                text,
                start,
                end,
                before,
                after,
                bounds: self.first_rect(&range),
                element_bounds: unsafe { editor.CurrentBoundingRectangle() }
                    .ok()
                    .map(|r| PxRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
                    .filter(|r| !r.is_empty()),
                rich,
                runs,
                formatting_unread,
            };
            self.stored = Some(Stored { token, focused, editor, range });
            Ok(field)
        }

        fn stored(&self, token: u64) -> Result<&Stored, ReadError> {
            self.stored.as_ref().filter(|s| s.token == token).ok_or(ReadError::Gone)
        }

        fn recheck(&self, token: u64) -> Result<Recheck, ReadError> {
            let stored = self.stored(token)?;
            let now = self.focused_element()?;
            let same_element = self.same(&now, &stored.focused);
            // SAFETY: here and below, COM calls on live, reference-counted interfaces, on the thread
            // that owns them.
            let pattern = unsafe { stored.editor.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
                .map_err(|_| ReadError::NoText)?;
            let selection = unsafe { pattern.GetSelection() }.map_err(|_| ReadError::NoText)?;
            let ranges = unsafe { selection.Length() }.unwrap_or(0).max(0) as usize;
            if ranges != 1 {
                return Ok(Recheck {
                    same_element,
                    ranges,
                    same_endpoints: false,
                    text: Vec::new(),
                    before: Vec::new(),
                    after: Vec::new(),
                });
            }
            let range = unsafe { selection.GetElement(0) }.map_err(|_| ReadError::NoText)?;
            let compare = |end: TextPatternRangeEndpoint| unsafe { range.CompareEndpoints(end, &stored.range, end) };
            let same_endpoints = compare(TextPatternRangeEndpoint_Start).is_ok_and(|c| c == 0)
                && compare(TextPatternRangeEndpoint_End).is_ok_and(|c| c == 0);
            let text = text_of(&range).unwrap_or_default();
            let document = unsafe { pattern.DocumentRange() }.map_err(|_| ReadError::NoText)?;
            let (before, after) = match (offsets(&document, &range), text_of(&document)) {
                (Some((start, end)), Some(whole)) => context(&whole, start, end),
                _ => (Vec::new(), Vec::new()),
            };
            Ok(Recheck { same_element, ranges, same_endpoints, text, before, after })
        }

        fn document(&self, token: u64) -> Result<Vec<u16>, ReadError> {
            let stored = self.stored(token)?;
            let now = self.focused_element()?;
            if !self.same(&now, &stored.focused) {
                return Err(ReadError::Gone);
            }
            let (_, pattern) = self.editor(&now).ok_or(ReadError::NoText)?;
            // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
            let document = unsafe { pattern.DocumentRange() }.map_err(|_| ReadError::NoText)?;
            text_of(&document).ok_or(ReadError::NoText)
        }

        fn focused_is(&self, token: u64) -> Result<bool, ReadError> {
            let stored = self.stored(token)?;
            Ok(self.same(&self.focused_element()?, &stored.focused))
        }

        /// The stored editor's text, while the stored element still has focus: Chromium's editor
        /// goes on reporting its selection once focus has moved to another control in its window,
        /// such as the address bar, where a paste would land.
        fn pattern(&self, token: u64) -> Result<IUIAutomationTextPattern, ReadError> {
            let stored = self.stored(token)?;
            let now = self.focused_element()?;
            if !self.same(&now, &stored.focused) {
                return Err(ReadError::Gone);
            }
            // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
            unsafe { stored.editor.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
                .map_err(|_| ReadError::NoText)
        }

        fn select(&self, token: u64, start: usize, end: usize) -> Result<(), ReadError> {
            let found = self.find(token, start, end)?;
            // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
            unsafe { found.Select() }.map_err(|_| ReadError::Failed("Select".into()))
        }

        /// A range of units `start..end` of the stored element's document, made by UI Automation
        /// so it can be selected.
        fn find(&self, token: u64, start: usize, end: usize) -> Result<IUIAutomationTextRange, ReadError> {
            let failed = |why: &str| ReadError::Failed(why.into());
            let pattern = self.pattern(token)?;
            // SAFETY: here and below, COM calls on live, reference-counted interfaces, on the thread
            // that owns them.
            let document = unsafe { pattern.DocumentRange() }.map_err(|_| ReadError::NoText)?;
            let whole = text_of(&document).ok_or(ReadError::NoText)?;
            let wanted = whole.get(start..end).filter(|w| !w.is_empty()).ok_or_else(|| failed("no such text"))?;
            // UI Automation selects only ranges it made. The field's own search finds the words,
            // passing the same words earlier in the document, but Chromium's lands past them by
            // a character or more for each block or list item before them. Where it doesn't land on
            // them, the range is stepped there a character at a time instead.
            let found = earlier_matches(&whole, wanted, start)
                .filter(|n| *n < MAX_SEARCHES)
                .and_then(|earlier| {
                    let text = BSTR::from_wide(wanted);
                    let scope = unsafe { document.Clone() }.ok()?;
                    let mut found = None;
                    for _ in 0..=earlier {
                        let hit = unsafe { scope.FindText(&text, false, false) }.ok()?;
                        unsafe {
                            scope.MoveEndpointByRange(
                                TextPatternRangeEndpoint_Start,
                                &hit,
                                TextPatternRangeEndpoint_End,
                            )
                        }
                        .ok()?;
                        found = Some(hit);
                    }
                    found
                })
                .filter(|found| offsets(&document, found) == Some((start, end)));
            let found = match found {
                Some(found) => found,
                None => {
                    let range = unsafe { document.Clone() }.map_err(|_| failed("Clone"))?;
                    // The range starts empty at the start of the document; its end goes first, so
                    // its start never passes it.
                    unsafe {
                        range.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start)
                    }
                    .map_err(|_| failed("MoveEndpointByRange"))?;
                    for (endpoint, target, side) in
                        [(TextPatternRangeEndpoint_End, end, 1), (TextPatternRangeEndpoint_Start, start, 0)]
                    {
                        let at = || offset(&document, &range, endpoint);
                        let by = |n: i32| unsafe { range.MoveEndpointByUnit(endpoint, TextUnit_Character, n) }.ok();
                        // An endpoint reached from outside the words can rest in the element before
                        // them, such as a list's bullet, where a selection can't start: one step
                        // into the words and back rests it in them.
                        let inward = if side == 0 { 1 } else { -1 };
                        let placed = step_to(target, at, by) && by(inward).is_some() && step_to(target, at, by);
                        if !placed {
                            let at = offsets(&document, &range);
                            return Err(failed(&format!("stepping reached {at:?}, not {start}..{end}")));
                        }
                    }
                    range
                }
            };
            let at = offsets(&document, &found);
            if at != Some((start, end)) {
                // Offsets only: capture.log holds no text.
                return Err(failed(&format!("the search found {at:?}, not {start}..{end}")));
            }
            Ok(found)
        }

        fn selection(&self, token: u64) -> Result<(usize, usize), ReadError> {
            let pattern = self.pattern(token)?;
            // SAFETY: COM calls on live, reference-counted interfaces, on the thread that owns them.
            let selection = unsafe { pattern.GetSelection() }.map_err(|_| ReadError::NoText)?;
            if unsafe { selection.Length() }.unwrap_or(0) != 1 {
                return Err(ReadError::NoText);
            }
            let range = unsafe { selection.GetElement(0) }.map_err(|_| ReadError::NoText)?;
            let document = unsafe { pattern.DocumentRange() }.map_err(|_| ReadError::NoText)?;
            offsets(&document, &range).ok_or(ReadError::NoText)
        }

        /// The formatting of `selection`, `selected`, in `editor`'s web field, from the elements
        /// that overlap it: None when they can't all be read in time, or don't read as `selected`,
        /// and whether a plain paste would risk losing formatting.
        fn formatting(
            &self,
            pattern: &IUIAutomationTextPattern,
            editor: &IUIAutomationElement,
            selection: &IUIAutomationTextRange,
            selected: &str,
            until: Instant,
        ) -> (Option<supereditr_core::rich::Rich>, bool) {
            let started = Instant::now();
            let mut budget = Budget { until, elements: FORMATTING_ELEMENTS };
            let elements = self.walk(pattern, editor, selection, &mut budget);
            let (read, unread) = formatting::read_walk(selected, elements.as_deref());
            super::super::trace(format_args!(
                "formatting: {} in {:?}",
                match (&elements, &read) {
                    (None, _) if Instant::now() >= until => "not read: time limit reached".to_string(),
                    (None, _) if budget.elements == 0 => "not read: element limit reached".to_string(),
                    (None, _) => "not read: UI Automation couldn't finish the walk".to_string(),
                    (Some(elements), None) => format!(
                        "not used: {} elements don't read as the selection{}",
                        elements.len(),
                        if unread { ", and they hold formatting" } else { "" }
                    ),
                    (Some(_), Some(read)) => format!(
                        "read, {}",
                        if read.root.formatted(&read.text) { "formatted" } else { "plain paragraphs" }
                    ),
                },
                started.elapsed()
            ));
            (read, unread)
        }

        /// The children of `parent` that overlap `selection`, each with its own.
        fn walk(
            &self,
            pattern: &IUIAutomationTextPattern,
            parent: &IUIAutomationElement,
            selection: &IUIAutomationTextRange,
            budget: &mut Budget,
        ) -> Option<Vec<Element>> {
            let walker = self.raw_walker.as_ref()?;
            let compare =
                |range: &IUIAutomationTextRange, end: TextPatternRangeEndpoint, other: TextPatternRangeEndpoint| {
                    // SAFETY: a COM call on live, reference-counted interfaces, on the thread that owns them.
                    unsafe { range.CompareEndpoints(end, selection, other) }.ok()
                };
            let (start, end) = (TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End);
            let mut out = Vec::new();
            // SAFETY: here and below, COM calls on live, reference-counted interfaces, on the thread
            // that owns them.
            let mut next = unsafe { walker.GetFirstChildElement(parent) }.ok();
            while let Some(element) = next {
                budget.spend()?;
                next = unsafe { walker.GetNextSiblingElement(&element) }.ok();
                let Ok(range) = (unsafe { pattern.RangeFromChild(&element) }) else { continue };
                // Past the selection's end, as every later sibling is.
                if compare(&range, start, end)? >= 0 {
                    break;
                }
                if compare(&range, end, start)? <= 0 {
                    continue;
                }
                let has_children = unsafe { walker.GetFirstChildElement(&element) }.is_ok();
                let content = if has_children {
                    Content::Children(self.walk(pattern, &element, selection, budget)?)
                } else {
                    let inside = unsafe { range.Clone() }.ok()?;
                    let mut offset = 0;
                    if compare(&range, start, start)? < 0 {
                        let before = unsafe { range.Clone() }.ok()?;
                        unsafe { before.MoveEndpointByRange(end, selection, start) }.ok()?;
                        offset = String::from_utf16_lossy(&text_of(&before)?).chars().count();
                        unsafe { inside.MoveEndpointByRange(start, selection, start) }.ok()?;
                    }
                    if compare(&range, end, end)? > 0 {
                        unsafe { inside.MoveEndpointByRange(end, selection, end) }.ok()?;
                    }
                    let text = String::from_utf16_lossy(&text_of(&inside)?);
                    Content::Text(Leaf { text, offset, style: self.style(&inside) })
                };
                let control_type = unsafe { element.CurrentControlType() }.map(|c| c.0).unwrap_or(0);
                let lower = |text: windows::core::Result<BSTR>| {
                    text.map(|t| t.display().to_string().to_lowercase()).unwrap_or_default()
                };
                let heading = unsafe { element.GetCurrentPropertyValue(UIA_HeadingLevelPropertyId) }
                    .ok()
                    .and_then(|value| i32::try_from(&value).ok())
                    .and_then(formatting::heading_level);
                let href = (control_type == formatting::HYPERLINK)
                    .then(|| unsafe {
                        element
                            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                            .and_then(|value| value.CurrentValue())
                    })
                    .and_then(Result::ok)
                    .map(|href| href.display().to_string())
                    .filter(|href| !href.is_empty());
                out.push(Element {
                    control_type,
                    role: lower(unsafe { element.CurrentAriaRole() }),
                    localized: lower(unsafe { element.CurrentLocalizedControlType() }),
                    heading,
                    href,
                    content,
                });
            }
            Some(out)
        }

        /// How the text in `range` is drawn. A value that's mixed or not supported counts as not.
        fn style(&self, range: &IUIAutomationTextRange) -> Style {
            // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
            let value = |id| unsafe { range.GetAttributeValue(id) }.ok();
            let number = |id| value(id).and_then(|v| i32::try_from(&v).ok());
            Style {
                bold: number(UIA_FontWeightAttributeId).is_some_and(formatting::bold),
                italic: value(UIA_IsItalicAttributeId).and_then(|v| bool::try_from(&v).ok()).unwrap_or(false),
                strike: number(UIA_StrikethroughStyleAttributeId).is_some_and(|style| style != 0),
                code: value(UIA_FontNameAttributeId)
                    .and_then(|v| variant_text(&v))
                    .is_some_and(|f| formatting::monospace(&f)),
            }
        }
    }

    fn text_of(range: &IUIAutomationTextRange) -> Option<Vec<u16>> {
        // SAFETY: a COM call on a live, reference-counted interface, on the thread that owns it.
        unsafe { range.GetText(MAX_TEXT) }.ok().map(|text| text.display().to_string().encode_utf16().collect())
    }

    /// UTF-16 offsets of a range's ends in the document.
    fn offsets(document: &IUIAutomationTextRange, range: &IUIAutomationTextRange) -> Option<(usize, usize)> {
        let start = offset(document, range, TextPatternRangeEndpoint_Start)?;
        let end = offset(document, range, TextPatternRangeEndpoint_End)?;
        Some((start, end.max(start)))
    }

    /// The UTF-16 offset of one of a range's ends in the document, from one read of the text before
    /// it.
    fn offset(
        document: &IUIAutomationTextRange,
        range: &IUIAutomationTextRange,
        end: TextPatternRangeEndpoint,
    ) -> Option<usize> {
        // SAFETY: COM calls on live, reference-counted interfaces, on the thread that owns them.
        unsafe {
            let prefix = document.Clone().ok()?;
            prefix.MoveEndpointByRange(TextPatternRangeEndpoint_End, range, end).ok()?;
            text_of(&prefix).map(|t| t.len())
        }
    }

    fn context(whole: &[u16], start: usize, end: usize) -> (Vec<u16>, Vec<u16>) {
        let start = start.min(whole.len());
        let end = end.clamp(start, whole.len());
        (whole[start.saturating_sub(CONTEXT)..start].to_vec(), whole[end..(end + CONTEXT).min(whole.len())].to_vec())
    }

    /// UI Automation on its worker.
    pub struct System {
        worker: Worker<Uia>,
    }

    impl System {
        pub fn new() -> Self {
            // About four of UI Automation's per-hop waits, after which a call can't still be
            // legitimately running.
            System { worker: Worker::new(Uia::new, Duration::from_millis(u64::from(TIMEOUT_MS) * 4 + 500)) }
        }

        /// Makes the first contact early: Chromium builds its accessibility tree when a client
        /// first asks.
        pub fn warm(&self) {
            let _ = self.worker.call(Duration::from_secs(3), |uia, _| {
                let _ = uia.focused_element();
            });
        }

        /// Asks for the focused element of a window that just came to the front, without waiting
        /// long: Firefox takes several seconds to turn its accessibility on, and Chromium builds its
        /// tree on the first request, so the first review there doesn't pay for it.
        pub fn touch(&self) {
            let _ = self.worker.call(Duration::from_millis(300), |uia, _| {
                let _ = uia.focused_element();
            });
        }
    }

    fn flatten<T>(result: Result<Result<T, ReadError>, CallError>) -> Result<T, ReadError> {
        result.map_err(ReadError::Call).and_then(|inner| inner)
    }

    impl Fields for System {
        fn focused(&self, limit: Duration) -> Result<Field, ReadError> {
            // Leave the last third for the remaining field checks. A browser's three-second
            // call can spend up to two seconds reaching and reading the selected elements.
            let formatting_until = Instant::now() + limit * 2 / 3;
            flatten(self.worker.call(limit, move |uia, generation| uia.read(generation, formatting_until)))
        }
        fn recheck(&self, token: u64, limit: Duration) -> Result<Recheck, ReadError> {
            flatten(self.worker.call(limit, move |uia, _| uia.recheck(token)))
        }
        fn document(&self, token: u64, limit: Duration) -> Result<Vec<u16>, ReadError> {
            flatten(self.worker.call(limit, move |uia, _| uia.document(token)))
        }
        fn focused_is(&self, token: u64, limit: Duration) -> Result<bool, ReadError> {
            flatten(self.worker.call(limit, move |uia, _| uia.focused_is(token)))
        }
        fn select(&self, token: u64, start: usize, end: usize, limit: Duration) -> Result<(), ReadError> {
            flatten(self.worker.call(limit, move |uia, _| uia.select(token, start, end)))
        }
        fn placeable(&self, token: u64, start: usize, end: usize, limit: Duration) -> Result<(), ReadError> {
            flatten(self.worker.call(limit, move |uia, _| uia.find(token, start, end).map(|_| ())))
        }
        fn selection(&self, token: u64, limit: Duration) -> Result<(usize, usize), ReadError> {
            flatten(self.worker.call(limit, move |uia, _| uia.selection(token)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A stand-in for UI Automation: each job may sleep, as a hung app makes a call do.
    #[derive(Default)]
    struct Fake {
        calls: Arc<AtomicUsize>,
    }

    fn worker(calls: Arc<AtomicUsize>, stuck_after: Duration) -> Worker<Fake> {
        Worker::new(move || Some(Fake { calls: calls.clone() }), stuck_after)
    }

    #[test]
    fn a_search_counts_the_same_words_before_the_ones_to_select() {
        let units = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
        let whole = units("Kyndal sent teh report. Kyndal sent teh report.");
        let teh = units("teh");
        assert_eq!(earlier_matches(&whole, &teh, 12), Some(0));
        assert_eq!(earlier_matches(&whole, &teh, 36), Some(1));
        assert_eq!(earlier_matches(&whole, &teh, 13), None, "a search never stops there");
        // Overlapping matches: a search goes on past each, so "aa" in "aaa" is at 0 only.
        assert_eq!(earlier_matches(&units("aaaa"), &units("aa"), 2), Some(1));
        assert_eq!(earlier_matches(&units("aaaa"), &units("aa"), 1), None);
        assert_eq!(earlier_matches(&whole, &[], 0), None);
        // Past emoji, in UTF-16 units.
        let whole = units("👋🏽 teh, teh");
        assert_eq!(earlier_matches(&whole, &teh, "👋🏽 teh, ".encode_utf16().count()), Some(1));
    }

    /// A field whose characters, as its own steps count them, skip some units of its text: a
    /// list's bullet "• " is one step, as Chromium's are. Positions are units of the text.
    struct Steps {
        stops: Vec<usize>,
        at: usize,
    }

    impl Steps {
        fn new(text: &str, one_step: &[&str]) -> Steps {
            let units: Vec<u16> = text.encode_utf16().collect();
            let mut stops = vec![0];
            let mut i = 0;
            while i < units.len() {
                let skip = one_step
                    .iter()
                    .map(|s| s.encode_utf16().collect::<Vec<u16>>())
                    .find(|s| units[i..].starts_with(s))
                    .map_or(1, |s| s.len());
                i += skip;
                stops.push(i);
            }
            Steps { stops, at: 0 }
        }

        fn by(&mut self, n: i32) -> Option<i32> {
            let index = self.stops.iter().position(|s| *s >= self.at)?;
            let to = (index as i64 + i64::from(n)).clamp(0, self.stops.len() as i64 - 1) as usize;
            self.at = self.stops[to];
            Some(to as i32 - index as i32)
        }
    }

    #[test]
    fn an_endpoint_is_stepped_to_its_place_when_the_fields_characters_arent_its_texts() {
        let text = "Notes\n• Apples\n• Pears\nSee you you soon.";
        let field = std::cell::RefCell::new(Steps::new(text, &["• "]));
        let step = |target: usize| step_to(target, || Some(field.borrow().at), |n| field.borrow_mut().by(n));
        // The second " you": a step a character for each unit passes both bullets' spaces.
        let second_you = text.encode_utf16().count() - " you soon.".encode_utf16().count();
        assert!(step(second_you), "at {}", field.borrow().at);
        assert_eq!(field.borrow().at, second_you);
        // Back again, past the bullets.
        assert!(step(3));
        assert_eq!(field.borrow().at, 3);
        // A place inside a bullet, where no step stops, isn't reached.
        assert!(!step("Notes\n•".encode_utf16().count()));
        // A field that won't move.
        assert!(!step_to(5, || Some(0), |_| Some(0)));
    }

    /// Steps `field` to each of `targets` in turn, from wherever the last left it, and the moves
    /// each took.
    fn step_each(field: &std::cell::RefCell<Steps>, targets: &[usize]) -> Vec<usize> {
        targets
            .iter()
            .map(|&target| {
                let moves = std::cell::Cell::new(0);
                let reached = step_to(
                    target,
                    || Some(field.borrow().at),
                    |n| {
                        moves.set(moves.get() + 1);
                        field.borrow_mut().by(n)
                    },
                );
                assert!(reached, "{target} not reached: at {}", field.borrow().at);
                assert_eq!(field.borrow().at, target);
                moves.get()
            })
            .collect()
    }

    #[test]
    fn an_endpoint_is_stepped_past_steps_of_several_units_without_going_back_and_forth() {
        let units = |text: &str| text.encode_utf16().count();
        // A numbered list: each item's number is one step of four units. From the end of "a",
        // a move of four characters passes "11. " and overshoots "b"; four back overshoots again.
        let text = "10. a\n11. b\n12. c";
        let field = std::cell::RefCell::new(Steps::new(text, &["10. ", "11. ", "12. "]));
        let moves = step_each(&field, &[units("10. a"), units("10. a\n11. "), units("10. a\n11. b\n12. "), 0]);
        assert!(moves.iter().all(|m| *m <= 3), "{moves:?}");
        // The number's own units, where no step rests, aren't reached.
        assert!(!step_to(units("10. a\n1"), || Some(field.borrow().at), |n| field.borrow_mut().by(n)));
        // Emoji of two units each, one step apiece: between them, from either side.
        let text = "a🎉🎉b";
        let field = std::cell::RefCell::new(Steps::new(text, &["🎉"]));
        step_each(&field, &[1, 3, 6, 3, 5, 1]);
        // Far into a long run of emoji, in a few moves: each try guesses from how far it still is.
        let text = format!("Brynlee {}{}", "🎉".repeat(3000), "x".repeat(3000));
        let field = std::cell::RefCell::new(Steps::new(&text, &["🎉"]));
        let moves =
            step_each(&field, &[units("Brynlee ") + 2 * 1500, units(&text) - 1500, units("Brynlee ") + 2 * 2999]);
        assert!(moves.iter().all(|m| *m <= 4), "{moves:?}");
    }

    #[test]
    fn an_answer_in_time_is_returned_with_its_generation() {
        let w = worker(Arc::default(), Duration::from_secs(5));
        assert_eq!(w.call(Duration::from_secs(1), |_, generation| generation), Ok(1));
        assert_eq!(w.call(Duration::from_secs(1), |_, generation| generation), Ok(2));
        assert_eq!(w.generation(), 2);
    }

    #[test]
    fn a_hung_call_times_out_and_the_worker_refuses_work_while_wedged() {
        let calls = Arc::new(AtomicUsize::new(0));
        let w = worker(calls.clone(), Duration::from_secs(5));
        let started = Instant::now();
        // Deadlines are long enough for a loaded CI machine to start the thread: a job that starts
        // after its deadline is skipped, and then nothing hangs.
        let hung = w.call(Duration::from_millis(200), |fake, _| {
            fake.calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(800));
        });
        assert_eq!(hung, Err(CallError::Timeout));
        assert!(started.elapsed() < Duration::from_millis(600), "the caller waits only until its deadline");
        assert_eq!(w.call(Duration::from_millis(50), |_, _| ()), Err(CallError::Wedged));
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(w.call(Duration::from_secs(1), |_, _| 7), Ok(7), "usable again once the call returned");
    }

    #[test]
    fn a_job_whose_deadline_passed_in_the_queue_never_runs() {
        let calls = Arc::new(AtomicUsize::new(0));
        let ran_late = Arc::new(AtomicUsize::new(0));
        let w = Arc::new(worker(calls.clone(), Duration::from_secs(5)));
        // Occupy the worker directly, so the next job waits in its queue.
        let jobs = w.thread.lock().unwrap().get_or_insert_with(|| w.spawn()).jobs.clone();
        jobs.send(Box::new(|_: &mut Fake| std::thread::sleep(Duration::from_millis(200)))).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        *w.thread.lock().unwrap().as_ref().unwrap().busy.lock().unwrap() = None; // seen as idle
        let late = ran_late.clone();
        let result = w.call(Duration::from_millis(50), move |_, _| {
            late.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(result, Err(CallError::Timeout));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(ran_late.load(Ordering::SeqCst), 0, "a selection change after its review ended never happens");
    }

    #[test]
    fn a_worker_stuck_too_long_is_replaced_a_few_times_then_reported_unavailable() {
        let w = worker(Arc::default(), Duration::from_millis(60));
        // Each hung call waits past `stuck_after`, and long enough for a fresh thread to start its job.
        for _ in 0..3 {
            let _ = w.call(Duration::from_millis(200), |_, _| std::thread::sleep(Duration::from_millis(1000)));
            // Replaced: a fresh thread answers.
            assert_eq!(w.call(Duration::from_secs(1), |_, _| 1), Ok(1));
        }
        let _ = w.call(Duration::from_millis(200), |_, _| std::thread::sleep(Duration::from_millis(1000)));
        assert_eq!(w.call(Duration::from_secs(1), |_, _| 1), Err(CallError::Unavailable));
    }

    #[test]
    fn a_state_that_cant_be_built_is_unavailable() {
        let w: Worker<Fake> = Worker::new(|| None, Duration::from_secs(1));
        assert_eq!(w.call(Duration::from_millis(200), |_, _| 1), Err(CallError::Unavailable));
    }
}
