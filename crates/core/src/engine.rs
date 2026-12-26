//! Orchestrates one review: instant local check, then a streamed model revision.

use crate::diff::{self, DiffView};
use crate::guard;
use crate::lang;
use crate::local::LocalChecker;
use crate::prompts::{self, Preset};
use crate::provider::{ChatRequest, ProviderError, ProviderKind, ProviderProfile, Providers};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(rename = "EngineEvent"))]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    /// Offline checker result, typically within a few milliseconds.
    Local {
        view: DiffView,
        ms: u64,
    },
    /// The model's revision so far.
    Partial {
        view: DiffView,
        #[serde(rename = "firstTokenMs")]
        first_token_ms: u64,
        /// Which model is writing, so the overlay can say when the backup took over.
        source: String,
    },
    Done(Outcome),
    Failed {
        message: String,
        #[serde(rename = "localOnly")]
        local_only: bool,
    },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub view: DiffView,
    pub text: String,
    pub source: String,
    pub first_token_ms: Option<u64>,
    pub total_ms: u64,
    /// Links, mentions, numbers or code changed by the edits initially accepted in the panel.
    pub changed_tokens: Vec<String>,
    /// Readability grade before and after, for selections long enough to score.
    pub grade_before: Option<i32>,
    pub grade_after: Option<i32>,
    /// Set when Apple Intelligence stood in for the chosen AI, saying why.
    pub backup_for: Option<String>,
    /// Changes (by id) that replace one of the author's own terms, offered as rejected, and the
    /// terms they would have dropped.
    pub kept: Vec<usize>,
    pub kept_terms: Vec<KeptTerm>,
    /// Words in the original that the dictionary doesn't know and the word list doesn't have yet;
    /// the panel offers to always keep one when its change is rejected.
    pub learnable: Vec<String>,
}

/// One of the author's terms a revision would have dropped, and the changes (by id) that drop it.
/// The panel says it kept the term only while one of those changes stays rejected.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct KeptTerm {
    pub term: String,
    pub changes: Vec<usize>,
}

impl Outcome {
    fn new(
        original: &str,
        view: DiffView,
        text: String,
        source: String,
        first_token_ms: Option<u64>,
        total_ms: u64,
    ) -> Self {
        Self {
            changed_tokens: guard::changed_tokens(original, &text),
            grade_before: guard::readability_grade(original),
            grade_after: guard::readability_grade(&text),
            view,
            text,
            source,
            first_token_ms,
            total_ms,
            backup_for: None,
            kept: Vec::new(),
            kept_terms: Vec::new(),
            learnable: Vec::new(),
        }
    }

    /// Small models swap coined words and acronyms for synonyms even when told not to
    /// ("glanceable" → "quick overview"), and may "fix" a name. Changes that drop one of those,
    /// or an entry from the author's word list, start out rejected.
    fn keep_authors_terms(&mut self, original: &str, words: &[String]) {
        let chars: Vec<char> = original.chars().collect();
        // Each term as the original spells it, wherever it appears: a listed "Rhyan" also finds
        // "rhyan".
        let mut spellings: Vec<String> = Vec::new();
        let terms = crate::words::found_in(original, words).into_iter().chain(crate::local::unfamiliar_terms(original));
        for term in terms {
            for (s, e) in crate::words::occurrences(original, &term) {
                let spelling: String = chars[s..e].iter().collect();
                if !spellings.contains(&spelling) {
                    spellings.push(spelling);
                }
            }
        }
        // A term the revision has fewer of was dropped somewhere: "Rhyan met Rhyan" → "Rhyan met
        // Ryan". A reworded sentence that only moves a term keeps the count.
        let count = |text: &str, term: &str| crate::words::spans(text, term).len();
        let dropped: Vec<String> =
            spellings.into_iter().filter(|t| count(&self.text, t) < count(original, t)).collect();
        for term in dropped {
            let spans = crate::words::spans(original, &term);
            let changes: Vec<usize> = self
                .view
                .segments
                .iter()
                .filter_map(|segment| match segment {
                    diff::Segment::Change { id, old, new, old_start, .. } => {
                        let (a, b) = (*old_start, old_start + old.chars().count());
                        // A change drops a term when the part of it the change covers is gone from
                        // its replacement: "Ct" → "Court" in "1234 Glenmoor Ct", but not "Rhyan" →
                        // "Rhyan,".
                        let drops = |&(s, e): &(usize, usize)| {
                            if a == b {
                                s < a && a < e
                            } else if a < e && s < b {
                                let part: String = chars[s.max(a)..e.min(b)].iter().collect();
                                !crate::words::contains(new, part.trim())
                            } else {
                                false
                            }
                        };
                        spans.iter().any(drops).then_some(*id)
                    }
                    _ => None,
                })
                .collect();
            for id in &changes {
                if !self.kept.contains(id) {
                    self.kept.push(*id);
                }
            }
            self.kept_terms.push(KeptTerm { term, changes });
        }
        self.kept.sort_unstable();
        if !self.kept.is_empty() {
            self.changed_tokens = guard::changed_tokens(original, &self.kept_text());
        }
    }

    /// The revision with the changes in `kept` left out: what quick fix and the CLI apply.
    pub fn kept_text(&self) -> String {
        diff::apply(&self.view, &self.kept.iter().copied().collect())
    }

    /// Words the panel may offer to add to the word list: unknown to the dictionary and not
    /// already listed.
    fn offer_to_learn(&mut self, original: &str, words: &[String]) {
        let listed: Vec<String> = crate::words::dictionary_words(words).map(str::to_lowercase).collect();
        self.learnable =
            crate::local::unknown_words(original).into_iter().filter(|w| !listed.contains(&w.to_lowercase())).collect();
    }
}

/// Everything a review is made from. Two equal jobs ask the AI the same question.
#[derive(Clone, PartialEq)]
pub struct Job {
    pub text: String,
    pub preset: Preset,
    pub steer: Option<String>,
    /// The AI the user chose. `None` means the built-in one: Apple Intelligence when this Mac has
    /// it, otherwise the offline checker alone.
    pub profile: Option<ProviderProfile>,
    pub style_notes: String,
    pub dialect: String,
    /// The author's word list: names and terms to keep exactly as written.
    pub words: Vec<String>,
    /// Character ranges of `text` the app shows as code but whose Markdown backticks are gone,
    /// such as a code span in a chat composer. They are kept exactly as written, like code in
    /// backticks.
    pub code: Vec<(usize, usize)>,
    /// Whether the offline checker may run. Off only for the CLI's `--no-local` and for tests that
    /// need the AI's answer alone.
    pub local_checks: bool,
    /// Whether Apple Intelligence may answer when `profile` is `None` or fails. Off for the CLI's
    /// `--offline` and for tests that need the offline checker alone.
    pub builtin_ai: bool,
}

#[derive(Clone, Default)]
pub struct Engine {
    pub providers: Providers,
    local: Arc<Mutex<Option<Arc<LocalChecker>>>>,
}

/// Minimum spacing between partial updates; the UI cannot show more than this anyway.
const FRAME: Duration = Duration::from_millis(30);

/// What to do when a review needs an AI and none answers. Apple Intelligence exists only on macOS.
#[cfg(target_os = "macos")]
const NEEDS_AI: &str = "Turn on Apple Intelligence or connect an AI in Settings to rewrite or check non-English text.";
#[cfg(not(target_os = "macos"))]
const NEEDS_AI: &str =
    "Connect an AI in Settings, such as Ollama on this computer, to rewrite or check non-English text.";

#[cfg(test)]
mod preview;
#[cfg(test)]
mod routing;

/// Only the provider operations needed during a review.
trait ReviewProviders {
    async fn builtin(&self) -> Option<ProviderProfile>;
    async fn stream(
        &self,
        profile: &ProviderProfile,
        request: &ChatRequest,
        on_delta: &mut (dyn FnMut(&str) + Send),
    ) -> Result<String, ProviderError>;
}

impl ReviewProviders for Providers {
    async fn builtin(&self) -> Option<ProviderProfile> {
        let profile = ProviderProfile::new(ProviderKind::AppleIntelligence);
        crate::provider::apple_helper_path(&profile.base_url)?;
        self.apple_status(&profile).await.available.then_some(profile)
    }

    async fn stream(
        &self,
        profile: &ProviderProfile,
        request: &ChatRequest,
        on_delta: &mut (dyn FnMut(&str) + Send),
    ) -> Result<String, ProviderError> {
        Providers::stream(self, profile, request, on_delta).await
    }
}

fn preview_due(last: &mut Option<Duration>, elapsed: Duration) -> bool {
    if last.is_some_and(|then| elapsed.saturating_sub(then) < FRAME) {
        return false;
    }
    *last = Some(elapsed);
    true
}

impl Engine {
    /// Warm the same checker a review with these settings will use.
    pub fn prepare(&self, dialect: &str, words: &[String]) {
        self.local(dialect, words);
    }

    fn local(&self, dialect: &str, words: &[String]) -> Arc<LocalChecker> {
        let dialect = crate::local::dialect_from_name(dialect);
        let mut local = self.local.lock().unwrap_or_else(|e| e.into_inner());
        match local.as_ref().filter(|checker| checker.dialect == dialect && checker.words == words) {
            Some(checker) => checker.clone(),
            None => {
                let checker = Arc::new(LocalChecker::new(dialect, words));
                *local = Some(checker.clone());
                checker
            }
        }
    }

    /// Apple's on-device model, when it is ready on this Mac. It reviews when no other AI is chosen
    /// and takes over when the chosen one can't answer.
    pub async fn builtin(&self) -> Option<ProviderProfile> {
        self.providers.builtin().await
    }

    pub async fn run(&self, job: Job, on_event: &mut (dyn FnMut(Event) + Send)) {
        self.run_with(&self.providers, job, on_event).await
    }

    async fn run_with(&self, providers: &impl ReviewProviders, job: Job, on_event: &mut (dyn FnMut(Event) + Send)) {
        // A secret is never reviewed: not by the offline checker, and never sent to any AI.
        if let Some(found) =
            crate::sensitive::find(&job.text).or_else(|| job.steer.as_deref().and_then(crate::sensitive::find))
        {
            on_event(Event::Failed { message: found.message(), local_only: false });
            return;
        }
        let started = Instant::now();
        let code: Vec<(usize, usize)> =
            guard::code_spans(&job.text).into_iter().chain(job.code.iter().copied()).collect();
        let english = lang::is_english(&job.text);
        let is_proofread = job.preset.id == "proofread" && job.steer.is_none();

        let profile = match job.profile.clone() {
            Some(profile) => Some(profile),
            None if job.builtin_ai => providers.builtin().await,
            None => None,
        };
        // The offline checker is the basic level: with no AI it is the review, and when the AI
        // fails it is the fallback. While an AI answers it stays out of the way, because its
        // guesses at unfamiliar words (acronyms, coined terms) are worse than the model's.
        let can_check_locally = job.local_checks && english;
        let Some(mut profile) = profile else {
            if !can_check_locally && english && is_proofread {
                on_event(Event::Failed {
                    message:
                        "Nothing is set up to check this text: no AI is available and the rule-based checker is off."
                            .into(),
                    local_only: false,
                });
                return;
            }
            let view = if can_check_locally {
                self.local_review(&job, &code, started, on_event)
            } else {
                diff::diff(&job.text, &job.text)
            };
            if !is_proofread || !english {
                on_event(Event::Failed { message: NEEDS_AI.into(), local_only: can_check_locally });
                return;
            }
            let text = diff::apply(&view, &Default::default());
            let total = started.elapsed().as_millis() as u64;
            let mut outcome = Outcome::new(&job.text, view, text, "Rule-based checker".into(), None, total);
            outcome.offer_to_learn(&job.text, &job.words);
            on_event(Event::Done(outcome));
            return;
        };

        let mut request = prompts::request_for(
            &job.text,
            &job.preset,
            job.steer.as_deref(),
            &job.style_notes,
            &job.dialect,
            &job.words,
        );

        let original = job.text.clone();
        let preserve_lists = |text: String| {
            if is_proofread { crate::policy::keep_list_markers(&original, &text) } else { text }
        };
        // The original is split into words once for the whole stream, not once per frame.
        let preview = diff::StreamPreview::new(&original);
        let mut raw = String::new();
        let mut first_token: Option<u64> = None;
        let mut last_frame = None;
        let mut source = source_name(&profile, false);
        let mut backup_for: Option<String> = None;
        let result = loop {
            let result = {
                let mut on_delta = |delta: &str| {
                    raw.push_str(delta);
                    let elapsed = started.elapsed();
                    let first = *first_token.get_or_insert(elapsed.as_millis() as u64);
                    if preview_due(&mut last_frame, elapsed) {
                        let partial = preserve_lists(prompts::clean_partial(&original, &raw));
                        on_event(Event::Partial {
                            view: preview.view(&partial),
                            first_token_ms: first,
                            source: source.clone(),
                        });
                    }
                };
                providers.stream(&profile, &request, &mut on_delta).await
            };
            // A chosen AI that fails before writing anything (offline, bad key, rate limit) hands
            // the review to Apple Intelligence. Once text has streamed, the failure is reported.
            if let Err(error) = &result
                && raw.is_empty()
                && profile.kind != ProviderKind::AppleIntelligence
                && job.builtin_ai
                && let Some(builtin) = providers.builtin().await
            {
                // The panel adds ". Apple Intelligence answered instead.", so no period of its own.
                let reason = error.to_string();
                backup_for =
                    Some(format!("{} couldn’t answer: {}", profile.kind.display_name(), reason.trim_end_matches('.')));
                profile = builtin;
                source = source_name(&profile, true);
                continue;
            }
            // Apple's on-device model can answer a selected question instead of proofreading it.
            // It gets one retry with guided generation, which asks for the edited text as a
            // structured result and tends to keep it on task. Guided output is slower and handles line
            // breaks worse, so it is never the first try; the checks below still apply to it.
            if let Ok(full) = &result
                && profile.kind == ProviderKind::AppleIntelligence
                && !request.guided
                && prompts::answers_instead_of_editing(
                    &original,
                    full,
                    &prompts::clean_output(&original, full),
                    is_proofread,
                )
            {
                request.guided = true;
                raw.clear();
                continue;
            }
            break result;
        };

        // On failure, fall back to the offline checker's result where it can help.
        let fail = |message: String, on_event: &mut (dyn FnMut(Event) + Send)| {
            if can_check_locally {
                self.local_review(&job, &code, started, on_event);
            }
            on_event(Event::Failed { message, local_only: can_check_locally });
        };
        match result.map(|full| (prompts::clean_output(&original, &full), full)) {
            // Checked after cleanup, so a reply of only wrapper tags can't erase the selection.
            Ok((text, _)) if text.trim().is_empty() && !original.trim().is_empty() => {
                fail("The model returned no text. Try again.".into(), on_event)
            }
            Ok((text, full)) if prompts::answers_instead_of_editing(&original, &full, &text, is_proofread) => fail(
                format!("{} answered the text instead of editing it. Try another AI.", source_name(&profile, false)),
                on_event,
            ),
            Ok((text, _)) => {
                let text = preserve_lists(text);
                // A small model can miss rule-level mistakes ("Their going" on some Macs' Apple
                // model). The offline checker's confident fixes (wrong-word rules, near-miss typos,
                // never guesses at unknown words) run over its result as a final pass, and the panel
                // shows them as the checker's. Cloud AIs get none: see `needs_final_pass`.
                let pass = (can_check_locally && profile.kind.needs_final_pass())
                    .then(|| self.local(&job.dialect, &job.words).check(&text))
                    .filter(|pass| pass.change_count > 0);
                let text = pass.as_ref().map_or(text, |pass| diff::apply(pass, &Default::default()));
                let mut view = diff::diff(&original, &text);
                if let Some(pass) = &pass {
                    diff::mark_rule_based(&mut view, pass);
                }
                // Code stays exactly as written, whatever the model or the final pass did to it.
                let view = diff::without_changes_in(view, &code);
                let text = diff::apply(&view, &Default::default());
                let total = started.elapsed().as_millis() as u64;
                let mut outcome = Outcome::new(&original, view, text, source, first_token, total);
                outcome.backup_for = backup_for;
                outcome.keep_authors_terms(&original, &job.words);
                outcome.offer_to_learn(&original, &job.words);
                on_event(Event::Done(outcome));
            }
            Err(error) => fail(error.to_string(), on_event),
        }
    }

    /// Runs the offline checker, leaving `code` alone, and reports its result as a `Local` event.
    fn local_review(
        &self,
        job: &Job,
        code: &[(usize, usize)],
        started: Instant,
        on_event: &mut (dyn FnMut(Event) + Send),
    ) -> DiffView {
        let view = diff::without_changes_in(self.local(&job.dialect, &job.words).check(&job.text), code);
        on_event(Event::Local { view: view.clone(), ms: started.elapsed().as_millis() as u64 });
        view
    }
}

/// How the overlay names the model that wrote a revision.
fn source_name(profile: &ProviderProfile, backup: bool) -> String {
    match (profile.kind, backup) {
        (ProviderKind::AppleIntelligence, false) => "Apple Intelligence".into(),
        (ProviderKind::AppleIntelligence, true) => "Apple Intelligence (backup)".into(),
        _ => profile.model.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn each_review_uses_its_own_spelling_even_after_a_stale_warm_up() {
        use harper_core::Dialect;
        let engine = Engine::default();
        let config = crate::Config::default();
        let mut job = Job {
            text: "We meet at noon.".into(),
            preset: config.default_preset().clone(),
            steer: None,
            profile: None,
            style_notes: String::new(),
            dialect: config.dialect,
            words: vec!["Brynlee".into()],
            code: Vec::new(),
            local_checks: true,
            builtin_ai: false,
        };
        engine.prepare("British English", &job.words);
        engine.prepare("American English", &job.words);
        for (name, expected) in [("British English", Dialect::British), ("American English", Dialect::American)] {
            job.dialect = name.into();
            engine.run(job.clone(), &mut |_| {}).await;
            let cached = engine.local.lock().unwrap().clone().unwrap();
            assert_eq!(cached.dialect, expected);
            assert_eq!(cached.words, job.words);
            assert!(Arc::ptr_eq(&cached, &engine.local(name, &job.words)));
        }
    }

    /// The changes a revision would start out with rejected, as their original text.
    fn kept(original: &str, revised: &str, words: &[&str]) -> Vec<String> {
        let mut outcome = Outcome::new(original, diff::diff(original, revised), revised.into(), String::new(), None, 0);
        outcome.keep_authors_terms(original, &words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        outcome
            .view
            .segments
            .iter()
            .filter_map(|s| match s {
                diff::Segment::Change { id, old, .. } if outcome.kept.contains(id) => Some(old.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn keeps_every_occurrence_of_a_listed_word() {
        assert_eq!(kept("Rhyan met Rhyan today.", "Rhyan met Ryan today.", &["Rhyan"]), vec!["Rhyan"]);
        assert_eq!(kept("then rhyan left.", "then Ryan left.", &["Rhyan"]), vec!["rhyan"]);
        assert!(kept("Rhyan met Rhyan today.", "Rhyan met Rhyan, today.", &["Rhyan"]).is_empty());
    }

    #[test]
    fn kept_text_leaves_out_rejected_changes() {
        let (original, revised) = ("I took Rhyan to tenis.", "I took Ryan to tennis.");
        let mut outcome = Outcome::new(original, diff::diff(original, revised), revised.into(), String::new(), None, 0);
        outcome.keep_authors_terms(original, &["Rhyan".to_string()]);
        assert_eq!(outcome.kept_text(), "I took Rhyan to tennis.");
    }

    #[test]
    fn keeps_phrases_whole() {
        let original = "Meet at 1234 Glenmoor Ct today.";
        assert_eq!(kept(original, "Meet at 1234 Glenmoor Court today.", &["1234 Glenmoor Ct"]), vec!["Ct"]);
        assert!(kept(original, "Meet at 1234 Glenmoor Ct, today.", &["1234 Glenmoor Ct"]).is_empty());
    }

    #[test]
    fn each_kept_term_names_the_changes_that_drop_it() {
        let (original, revised) = ("Rhyan met Brynlee and Rhyan.", "Ryan met Brynn and Ryan.");
        let mut outcome = Outcome::new(original, diff::diff(original, revised), revised.into(), String::new(), None, 0);
        outcome.keep_authors_terms(original, &["Rhyan".to_string(), "Brynlee".to_string()]);
        let id_of = |text: &str| {
            outcome
                .view
                .segments
                .iter()
                .filter_map(|s| match s {
                    diff::Segment::Change { id, old, .. } if old == text => Some(*id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let terms: Vec<(&str, Vec<usize>)> =
            outcome.kept_terms.iter().map(|k| (k.term.as_str(), k.changes.clone())).collect();
        assert_eq!(terms, vec![("Rhyan", id_of("Rhyan")), ("Brynlee", id_of("Brynlee"))]);
        assert_eq!(id_of("Rhyan").len(), 2);
    }

    #[test]
    fn a_held_shift_typo_is_not_kept() {
        let original = "What about it ?  THis space is moving fast.";
        let revised = "What about it? This space is moving fast.";
        assert!(kept(original, revised, &[]).is_empty());
        // Acronyms still are.
        assert_eq!(kept("Check the KPI and IDs.", "Check the metric and identifiers.", &[]), vec!["KPI", "IDs"]);
        // So are words the dictionary spells with two capitals.
        for unit in ["GHz", "MHz", "MSc"] {
            let original = format!("It is a {unit} thing.");
            assert_eq!(kept(&original, "It is a different thing.", &[]), vec![unit], "{unit}");
        }
    }

    #[test]
    fn a_kept_term_is_never_doubled() {
        // "THis" listed by the author: rejecting its change keeps it, with no "This" added beside it.
        let (original, revised) = ("What?  THis space", "What? This space");
        let mut outcome = Outcome::new(original, diff::diff(original, revised), revised.into(), String::new(), None, 0);
        outcome.keep_authors_terms(original, &["THis".to_string()]);
        assert_eq!(outcome.kept_text(), "What?  THis space");
    }

    #[test]
    fn a_moved_term_is_not_dropped() {
        let original = "Show a glanceable dashboard.";
        assert!(kept(original, "Show a dashboard that is glanceable.", &[]).is_empty());
    }
}
