//! Notices when the main thread stops answering, and logs what it was doing to capture.log. GTK runs
//! every window there, so while it's stuck the panel can't open and Hyprland soon calls SuperEditr
//! "not responding". The log names the command SuperEditr was running on it, if any, and what the
//! thread waits on in the kernel; no text.

use super::trace;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;

/// How long the main thread may go without answering before it's logged: under Hyprland's 7.5 s
/// (five missed pings, 1.5 s apart) before it shows its dialog.
const LIMIT: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_secs(1);

/// The command running on the main thread, and since when.
static RUNNING: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// While it's kept, a command is marked as running on the main thread; dropping it puts back the
/// one before.
pub struct RunningCommand(Option<(String, Instant)>);

impl Drop for RunningCommand {
    fn drop(&mut self) {
        *crate::platform::lock(&RUNNING) = self.0.take();
    }
}

/// Marks a command as running on the main thread. Commands that aren't async run there, inside the
/// invoke handler.
pub fn running_command(name: &str) -> RunningCommand {
    RunningCommand(crate::platform::lock(&RUNNING).replace((name.to_string(), Instant::now())))
}

/// What the watchdog reports.
#[derive(Debug, PartialEq)]
enum Event {
    Stuck(Duration),
    Answered(Duration),
    LateReply(Duration),
}

/// One outstanding check-in. The UI records its own response time so a delayed watchdog
/// can distinguish a late answer from a prompt answer observed late.
#[derive(Default)]
struct Watch {
    reported: bool,
}

impl Watch {
    fn look(&mut self, reply: Option<Duration>, elapsed: Duration) -> Option<Event> {
        match reply {
            Some(took) if self.reported => Some(Event::Answered(took)),
            Some(took) if took >= LIMIT => Some(Event::LateReply(took)),
            None if elapsed >= LIMIT && !self.reported => {
                self.reported = true;
                Some(Event::Stuck(elapsed))
            }
            _ => None,
        }
    }
}

/// The calling thread's ID, from `/proc/thread-self` ("1234/task/1240").
fn thread_id() -> Option<u32> {
    let link = std::fs::read_link("/proc/thread-self").ok()?;
    link.to_str()?.rsplit('/').next()?.parse().ok()
}

/// What the thread is waiting on in the kernel: its wait channel and the system call it's in, by
/// number (x86-64: 7 poll, 202 futex, 271 ppoll, 42 connect, 0 read).
fn kernel_wait(tid: u32) -> String {
    let read = |what: &str| std::fs::read_to_string(format!("/proc/self/task/{tid}/{what}")).unwrap_or_default();
    let wchan = read("wchan");
    let syscall = read("syscall");
    let state =
        read("stat").rsplit(')').next().and_then(|rest| rest.split_whitespace().next()).unwrap_or("?").to_string();
    format!(
        "state {state}, waiting in {}, system call {}",
        if wchan.is_empty() || wchan == "0" { "nothing" } else { wchan.trim() },
        syscall.split_whitespace().next().unwrap_or("?")
    )
}

/// Starts the watchdog: once a second it asks the main thread to check in.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    let _ = std::thread::Builder::new().name("main-watchdog".into()).spawn(move || {
        let main_tid = Arc::new(OnceLock::new());
        loop {
            let reply = Arc::new(OnceLock::new());
            let answered = reply.clone();
            let tid = main_tid.clone();
            let sent = Instant::now();
            if app
                .run_on_main_thread(move || {
                    tid.get_or_init(thread_id);
                    let _ = answered.set(sent.elapsed());
                })
                .is_err()
            {
                break;
            }

            let mut watch = Watch::default();
            loop {
                std::thread::sleep(TICK);
                let elapsed = sent.elapsed();
                let took = reply.get().copied();
                match watch.look(took, elapsed) {
                    Some(Event::Stuck(silent)) => {
                        let command = match &*crate::platform::lock(&RUNNING) {
                            Some((name, since)) => {
                                format!("running the command {name} for {:.1} s", since.elapsed().as_secs_f64())
                            }
                            None => "in no SuperEditr command".into(),
                        };
                        let wait = main_tid
                            .get()
                            .copied()
                            .flatten()
                            .map(kernel_wait)
                            .unwrap_or_else(|| "thread unknown".into());
                        trace(format_args!(
                            "{}",
                            crate::platform::log_lines::MainThreadSilent { silent, command: &command, wait: &wait }
                        ));
                    }
                    Some(Event::Answered(silent)) => {
                        trace(format_args!("main thread answered again after {:.1} s", silent.as_secs_f64()))
                    }
                    Some(Event::LateReply(took)) => {
                        trace(format_args!("{}", crate::platform::log_lines::MainThreadLate { took }))
                    }
                    None => {}
                }
                if took.is_some() {
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    #[test]
    fn a_prompt_answer_seen_by_a_delayed_watchdog_is_not_a_stall() {
        assert_eq!(Watch::default().look(Some(s(0.1)), s(41.0)), None);
        assert_eq!(Watch::default().look(Some(s(4.999)), s(6.0)), None);
    }

    #[test]
    fn a_slow_reply_seen_before_the_next_check_is_reported() {
        let mut watch = Watch::default();
        assert_eq!(watch.look(None, s(4.0)), None);
        assert_eq!(watch.look(Some(s(40.0)), s(41.0)), Some(Event::LateReply(s(40.0))));
        assert_eq!(Watch::default().look(Some(LIMIT), s(6.0)), Some(Event::LateReply(LIMIT)));
    }

    #[test]
    fn a_silence_is_reported_once_and_then_its_end() {
        let mut watch = Watch::default();
        assert_eq!(watch.look(None, s(4.0)), None);
        assert_eq!(watch.look(None, s(5.0)), Some(Event::Stuck(s(5.0))));
        assert_eq!(watch.look(None, s(30.0)), None);
        assert_eq!(watch.look(Some(s(41.0)), s(42.0)), Some(Event::Answered(s(41.0))));
    }

    #[test]
    fn the_running_command_is_restored_when_one_runs_inside_another() {
        let outer = running_command("outer");
        {
            let _inner = running_command("inner");
            assert_eq!(RUNNING.lock().unwrap().as_ref().map(|(name, _)| name.as_str()), Some("inner"));
        }
        assert_eq!(RUNNING.lock().unwrap().as_ref().map(|(name, _)| name.as_str()), Some("outer"));
        drop(outer);
        assert!(RUNNING.lock().unwrap().is_none());
    }

    #[test]
    fn this_threads_id_and_kernel_wait_can_be_read() {
        let tid = thread_id().unwrap();
        assert!(tid > 0);
        assert!(kernel_wait(tid).starts_with("state R"));
    }
}
