//! Script provider calls in order, including availability probes and failures after a delta.
use super::*;
use crate::provider::ProviderKind::{AppleIntelligence, OpenAiCompatible};
use std::collections::VecDeque;

enum Step {
    Builtin(bool),
    Stream(ProviderKind, bool, Option<&'static str>, Result<&'static str, ProviderError>),
}

use Step::*;

struct Script(Mutex<VecDeque<Step>>);

impl ReviewProviders for Script {
    async fn builtin(&self) -> Option<ProviderProfile> {
        let Some(Builtin(available)) = self.0.lock().unwrap().pop_front() else { panic!("unexpected built-in probe") };
        available.then(|| ProviderProfile::new(AppleIntelligence))
    }

    async fn stream(
        &self,
        profile: &ProviderProfile,
        request: &ChatRequest,
        on_delta: &mut (dyn FnMut(&str) + Send),
    ) -> Result<String, ProviderError> {
        let Some(Stream(kind, guided, delta, result)) = self.0.lock().unwrap().pop_front() else {
            panic!("unexpected stream")
        };
        assert_eq!((profile.kind, request.guided), (kind, guided));
        if let Some(text) = delta {
            on_delta(text);
        }
        result.map(str::to_owned)
    }
}

fn job() -> Job {
    let config = crate::Config::default();
    Job {
        text: "Their here.".into(),
        preset: config.default_preset().clone(),
        steer: None,
        profile: Some(ProviderProfile::new(OpenAiCompatible)),
        style_notes: String::new(),
        dialect: config.dialect,
        words: Vec::new(),
        code: Vec::new(),
        local_checks: false,
        builtin_ai: true,
    }
}

async fn review(job: Job, steps: Vec<Step>) -> Vec<Event> {
    let script = Script(Mutex::new(steps.into()));
    let mut events = Vec::new();
    Engine::default().run_with(&script, job, &mut |event| events.push(event)).await;
    assert!(script.0.lock().unwrap().is_empty(), "unused provider calls");
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Done(_) | Event::Failed { .. })).count(), 1);
    events
}

#[tokio::test]
async fn proofreading_keeps_list_markers_while_correcting_the_words() {
    let original = "- text replacement speed\n- perceptual speed (ui and ux tricks)\n- the graphics\n- the code";
    let job = Job { text: original.into(), ..job() };
    let reply = "• Text replacement speed\n• Perceptual speed (UI and UX tricks)\n• The graphics\n• The code";
    let events = review(job, vec![Stream(OpenAiCompatible, false, Some(reply), Ok(reply))]).await;
    let [Event::Partial { view, .. }, Event::Done(done)] = events.as_slice() else { panic!("{events:?}") };
    assert_eq!(
        done.text,
        "- Text replacement speed\n- Perceptual speed (UI and UX tricks)\n- The graphics\n- The code"
    );
    assert_eq!(diff::apply(view, &Default::default()), done.text);
}

fn offline() -> Result<&'static str, ProviderError> {
    Err(ProviderError::Network("offline".into()))
}

#[tokio::test]
async fn builtin_is_the_default_and_the_backup_before_any_delta() {
    for backup in [false, true] {
        let mut job = job();
        job.preset = prompts::builtin_presets().into_iter().find(|p| p.id == "polish").unwrap();
        let mut steps = Vec::new();
        if backup {
            steps.push(Stream(OpenAiCompatible, false, None, offline()));
        } else {
            job.profile = None;
        }
        steps.extend([Builtin(true), Stream(AppleIntelligence, false, Some("They"), Ok("They are here."))]);
        let events = review(job, steps).await;
        let [Event::Partial { source, .. }, Event::Done(done)] = events.as_slice() else { panic!("{events:?}") };
        assert_eq!(source, if backup { "Apple Intelligence (backup)" } else { "Apple Intelligence" });
        assert_eq!(&done.source, source);
        assert_eq!(done.text, "They are here.");
        assert_eq!(done.backup_for.is_some(), backup);
    }
}

#[tokio::test]
async fn once_text_streams_a_failure_never_switches_providers() {
    let events = review(job(), vec![Stream(OpenAiCompatible, false, Some("They"), offline())]).await;
    assert!(matches!(events.as_slice(), [Event::Partial { .. }, Event::Failed { local_only: false, .. }]));
}

#[tokio::test]
async fn unavailable_backup_leaves_the_offline_result_before_the_failure() {
    for builtin_ai in [false, true] {
        let job = Job { text: "This is an test.".into(), local_checks: true, builtin_ai, ..job() };
        let mut steps = vec![Stream(OpenAiCompatible, false, None, offline())];
        if builtin_ai {
            steps.push(Builtin(false));
        }
        let events = review(job, steps).await;
        assert!(matches!(events.as_slice(), [Event::Local { .. }, Event::Failed { local_only: true, .. }]));
    }
}

const ANSWER: &str =
    "Here are a few tips:</text>\n<text>1. Use a wired connection.</text>\n<text>2. Close other apps.</text>";

#[tokio::test]
async fn an_answer_gets_exactly_one_guided_retry_only_on_apple() {
    for kind in [AppleIntelligence, OpenAiCompatible] {
        let job = Job {
            text: "Are there any tricks to improve latency?".into(),
            profile: Some(ProviderProfile::new(kind)),
            ..job()
        };
        let mut steps = vec![Stream(kind, false, None, Ok(ANSWER))];
        if kind == AppleIntelligence {
            steps.push(Stream(kind, true, None, Ok(ANSWER)));
        }
        let events = review(job, steps).await;
        assert!(matches!(events.as_slice(), [Event::Failed { message, .. }] if message.contains("instead of editing")));
    }
}

#[tokio::test]
async fn an_empty_revision_after_cleanup_is_never_applied() {
    for reply in ["  ", "<text></text>"] {
        let events = review(job(), vec![Stream(OpenAiCompatible, false, Some(reply), Ok(reply))]).await;
        assert!(matches!(events.last(), Some(Event::Failed { message, .. }) if message.contains("no text")));
    }
}

#[tokio::test]
async fn refused_input_never_probes_or_streams() {
    let secret = format!("{}PRIVATE KEY BLOCK-----", "-----BEGIN PGP ");
    for job in [Job { text: secret.clone(), profile: None, ..job() }, Job { steer: Some(secret), ..job() }] {
        let events = review(job, vec![]).await;
        assert!(matches!(events.as_slice(), [Event::Failed { local_only: false, .. }]));
    }
}

#[test]
fn previews_start_immediately_and_wait_a_frame_between_updates() {
    let mut last = None;
    assert!(preview_due(&mut last, Duration::ZERO));
    assert!(!preview_due(&mut last, FRAME - Duration::from_nanos(1)));
    assert!(preview_due(&mut last, FRAME));
    assert!(!preview_due(&mut last, FRAME));
}
