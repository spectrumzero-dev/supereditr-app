use super::*;

#[test]
fn an_unavailable_credential_store_only_blocks_providers_that_require_a_key() {
    let dir = std::env::temp_dir().join(format!("supereditr-optional-key-{}", std::process::id()));
    let state = AppState::new(dir.join("settings.json"));
    let store = secrets::FakeSecrets { unavailable: true, ..Default::default() };
    let local = ProviderProfile::new(ProviderKind::OpenAiCompatible);
    let cloud = ProviderProfile::new(ProviderKind::OpenAi);
    assert_eq!(state.profile_key_from(&store, &local).unwrap(), None);
    assert!(state.read_key(&store, local.kind, &local.id).is_err(), "the missing store was not cached");
    assert!(state.profile_key_from(&store, &cloud).is_err());

    let store = secrets::FakeSecrets::default();
    store.set(local.kind, &local.id, "test-key").unwrap();
    assert_eq!(state.profile_key_from(&store, &local).unwrap().as_deref(), Some("test-key"));
}

#[test]
fn startup_skips_degraded_files_and_retry_adopts_repaired_privacy_and_destination() {
    let dir = std::env::temp_dir().join(format!("supereditr-recovery-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    let missing = AppState::new(path.clone());
    assert!(missing.allow_startup_settings_changes());

    let broken = br#"{"auto_popup": true, "excluded_apps": false, "active_provider": "future"}"#;
    for bytes in [b"{".as_slice(), broken] {
        std::fs::write(&path, bytes).unwrap();
        let state = AppState::new(path.clone());
        assert!(!state.allow_startup_settings_changes());
        assert!(!state.automatic_enabled());
        assert!(state.active_profile().is_none());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    std::fs::write(&path, b"{").unwrap();
    let state = AppState::new(path.clone());
    let (stale, revision) = state.config_at_revision();
    assert!(state.save_config(stale.clone()).is_err());

    let repaired = br#"{"auto_popup": true, "excluded_apps": ["com.example.quillpoint"]}"#;
    std::fs::write(&path, repaired).unwrap();
    state.retry_settings(|| ConfigFile::load(&path));
    assert!(state.allow_startup_settings_changes());
    assert!(state.automatic_enabled());
    assert!(state.config().is_excluded("com.example.quillpoint"));
    assert_eq!(state.save_config_based_on(stale, Some(revision)).unwrap(), None);
    assert_eq!(std::fs::read(&path).unwrap(), repaired);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_native_edits_commit_against_the_latest_settings() {
    let dir = std::env::temp_dir().join(format!("supereditr-native-edits-{}", std::process::id()));
    let path = dir.join("settings.json");
    let state = AppState::new(path.clone());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            state
                .update_config(None, |_, config| config.set_excluded("com.example.QuillPoint", true).then_some(()))
                .unwrap();
        });
        scope.spawn(|| {
            state
                .update_config(None, |_, config| {
                    supereditr_core::words::add(&mut config.words, "Brynlee").then_some(())
                })
                .unwrap();
        });
    });
    let saved = ConfigFile::load(&path).config;
    assert_eq!(saved.words, ["Brynlee"]);
    assert!(saved.is_excluded("com.example.quillpoint"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_explicit_builtin_choice_repairs_a_malformed_destination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, br#"{"active_provider": false}"#).unwrap();
    let state = AppState::new(path.clone());
    assert!(state.configured_profile().is_none());

    state
        .update_config(None, |_, config| {
            config.always_show_tips = false;
            Some(())
        })
        .unwrap();
    assert!(!ConfigFile::load(&path).destination_safe);
    state.use_builtin_provider().unwrap();

    let repaired = ConfigFile::load(&path);
    assert!(repaired.destination_safe);
    assert!(repaired.config.active_provider.is_none());
    assert!(!repaired.config.always_show_tips);
}

#[test]
fn a_save_based_on_settings_read_before_another_save_is_refused() {
    let dir = std::env::temp_dir().join(format!("supereditr-revision-{}", std::process::id()));
    let state = AppState::new(dir.join("settings.json"));
    let (settings_copy, read_at) = state.config_at_revision();
    // The menu bar turns SuperEditr off in Notes while Settings has its copy.
    let mut menu = state.config();
    menu.set_excluded("com.apple.Notes", true);
    state.save_config(menu).unwrap();
    // Settings' save of its older copy is refused, so Notes stays excluded.
    let mut edited = settings_copy;
    edited.style_notes = "Short sentences.".into();
    assert_eq!(state.save_config_based_on(edited.clone(), Some(read_at)).unwrap(), None);
    assert!(state.config().is_excluded("com.apple.Notes"));
    assert!(ConfigFile::load(&dir.join("settings.json")).config.is_excluded("com.apple.Notes"));
    // Based on the current revision, the same save goes through.
    let (_, now) = state.config_at_revision();
    assert_eq!(state.save_config_based_on(edited, Some(now)).unwrap(), Some(now + 1));
    assert_eq!(state.config().style_notes, "Short sentences.");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saving_the_settings_or_a_key_forgets_the_kept_reviews() {
    let dir = std::env::temp_dir().join(format!("supereditr-last-review-{}", std::process::id()));
    let state = AppState::new(dir.join("settings.json"));
    let now = Instant::now();
    // Any style's result kept for the selection: `last_style` finds none once all are gone.
    let shown_again = |state: &AppState| {
        let (_, captured, job) = crate::last_review::tests::example(now);
        state.last_review.last_style(&captured, now).is_some()
            || state.last_review.recall(&captured, &job, now).is_some()
    };
    state.last_review.remember(state.last_review.generation(), crate::last_review::tests::example(now).0);
    assert!(shown_again(&state));
    let mut config = state.config();
    config.words.push("Kyndal".into());
    state.save_config(config).unwrap();
    assert!(!shown_again(&state), "a settings save");

    state.last_review.remember(state.last_review.generation(), crate::last_review::tests::example(now).0);
    state.set_cached_key(ProviderKind::Anthropic, "anthropic", Some("sk-ant-0123456789".into()));
    assert!(!shown_again(&state), "a new API key");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review number `id` of a selection in "Try it now", as a shortcut opens it.
fn session(id: u64, text: &str) -> Session {
    let bounds = Rect { x: 10.0, y: 10.0, width: 300.0, height: 20.0 };
    Session {
        id,
        capture: crate::platform::playground_capture(text.into(), bounds),
        keyboard: true,
        anchor: Some(bounds),
        height: 210.0,
        task: None,
        run: 0,
        proofread: false,
        following: None,
    }
}

fn reviewing(id: u64) -> ReviewState {
    let mut review = ReviewState::new(Instant::now());
    assert!(review.begin(session(id, "Brynlee sent the KPI updaet.")).is_none());
    review
}

#[test]
fn a_later_run_replaces_the_current_one_and_an_earlier_one_is_refused() {
    let mut review = reviewing(1);
    assert!(review.start_run(1, 0, true).is_some(), "the run the review starts with");
    assert!(review.session().unwrap().proofread);
    assert_eq!(review.start_run(1, 2, false).map(|s| s.run), Some(2));
    assert!(review.start_run(1, 1, true).is_none(), "run 1 was asked for before run 2");
    let current = review.session().unwrap();
    assert_eq!(current.run, 2);
    assert!(!current.proofread, "a refused run changes nothing");
    assert!(review.start_run(1, 2, true).is_some(), "the same run again, as R asks");
}

#[test]
fn a_run_for_a_review_that_has_ended_starts_nothing() {
    let mut review = reviewing(2);
    assert!(review.start_run(1, 5, false).is_none());
    assert!(ReviewState::new(Instant::now()).start_run(2, 0, false).is_none());
}

#[test]
fn a_second_review_replaces_the_first_and_hands_it_back() {
    let mut review = reviewing(1);
    let replaced = review.begin(session(2, "Kyndal wrote the OKR draft.")).unwrap();
    assert_eq!(replaced.id, 1);
    assert_eq!(review.session().unwrap().id, 2);
    assert!(review.current(1).is_none());
    assert!(review.is_showing_text("Kyndal wrote the OKR draft."));
    assert!(!review.is_showing_text("Brynlee sent the KPI updaet."));
}

#[test]
fn a_notice_ends_the_review_and_a_new_review_hides_the_notice() {
    let mut review = reviewing(1);
    assert_eq!(review.show_notice().map(|s| s.id), Some(1));
    assert!(review.session().is_none());
    assert!(review.notice_visible() && review.showing());
    assert!(review.begin(session(2, "Rhyan sent the KPI report.")).is_none());
    assert!(!review.notice_visible());
    assert!(review.showing());
}

#[test]
fn the_quiet_period_starts_with_a_fix_and_ends_after_quiet() {
    let start = Instant::now();
    let mut review = ReviewState::new(start);
    assert!(!review.is_quiet(start), "nothing was applied yet");
    review.start_quiet(start);
    assert!(review.is_quiet(start));
    assert!(review.is_quiet(start + QUIET - Duration::from_millis(1)));
    assert!(!review.is_quiet(start + QUIET));
}

#[test]
fn typing_closes_the_panel_except_during_the_quiet_period() {
    let start = Instant::now();
    let mut review = ReviewState::new(start);
    assert!(!review.closes_on_interaction(start), "nothing is showing");
    review.show_notice();
    assert!(review.closes_on_interaction(start));
    review.start_quiet(start);
    assert!(!review.closes_on_interaction(start + Duration::from_millis(100)));
    assert!(review.closes_on_interaction(start + QUIET));
}

#[test]
fn dismissing_a_review_that_is_no_longer_current_leaves_the_new_one() {
    let mut review = reviewing(1);
    review.begin(session(2, "Kyndal wrote the OKR draft."));
    assert!(matches!(review.dismiss(Some(1)), Dismissal::NotCurrent));
    assert_eq!(review.session().unwrap().id, 2);
    assert!(matches!(review.dismiss(Some(2)), Dismissal::Close(Some(ended)) if ended.id == 2));
    assert!(!review.showing());
}

#[test]
fn dismissing_closes_a_notice_only_when_no_review_is_named() {
    let mut review = ReviewState::new(Instant::now());
    review.show_notice();
    assert!(matches!(review.dismiss(Some(3)), Dismissal::NotCurrent), "a notice has no review number");
    assert!(review.notice_visible());
    assert!(matches!(review.dismiss(None), Dismissal::Close(None)));
    assert!(!review.notice_visible());
    assert!(matches!(review.dismiss(None), Dismissal::Close(None)), "closing nothing still hides the panel");
}

#[test]
fn applying_keeps_the_review_until_its_text_is_written() {
    let mut review = reviewing(1);
    review.start_run(1, 0, true);
    assert!(review.apply(2).is_none(), "another review");
    let applying = review.apply(1).unwrap();
    assert!(applying.proofread);
    assert_eq!(applying.capture.text, "Brynlee sent the KPI updaet.");
    assert_eq!(review.reviewed_pid(), Some(applying.capture.pid), "still showing while it's written");
    assert_eq!(review.end(1).map(|s| s.id), Some(1));
    assert!(review.apply(1).is_none(), "the review has ended");
}

#[test]
fn a_review_that_begins_while_text_is_written_outlasts_the_earlier_one() {
    let mut review = reviewing(1);
    assert!(review.apply(1).is_some());
    // The user opens a new review while the first one's text is written into the app.
    assert_eq!(review.begin(session(2, "Kyndal wrote the OKR draft.")).map(|s| s.id), Some(1));
    assert!(review.end(1).is_none(), "the first review had already ended");
    assert_eq!(review.session().map(|s| s.id), Some(2), "the new review stays");
    assert_eq!(review.end(2).map(|s| s.id), Some(2));
    assert!(!review.showing());
}

#[test]
fn a_review_that_couldnt_be_written_comes_back_with_the_keys() {
    let mut review = ReviewState::new(Instant::now());
    let mut automatic = session(1, "Brynlee sent the KPI updaet.");
    automatic.keyboard = false;
    review.begin(automatic);
    let mut following = None;
    assert!(!review.reopen(2, &mut following), "another review");
    assert!(!review.keyboard_review_open());
    assert!(review.reopen(1, &mut following));
    assert!(review.keyboard_review_open());
}

#[test]
fn the_shortcut_takes_the_keys_only_from_an_automatic_review() {
    let mut review = ReviewState::new(Instant::now());
    assert_eq!(review.take_keyboard(), None, "nothing is showing");
    let mut automatic = session(4, "Kyndal wrote the OKR draft.");
    automatic.keyboard = false;
    review.begin(automatic);
    assert!(!review.keyboard_review_open());
    assert_eq!(review.automatic_review(), Some(4));
    assert_eq!(review.take_keyboard(), Some(4));
    assert!(review.keyboard_review_open());
    assert_eq!(review.automatic_review(), None, "it has the keys now");
    assert_eq!(review.take_keyboard(), None, "it has the keys already: the shortcut starts a new review");
}

#[test]
fn resizing_keeps_the_height_and_returns_where_the_selection_is() {
    let mut review = ReviewState::new(Instant::now());
    assert_eq!(review.resize(300.0), None);
    review.begin(session(1, "Rhyan sent the KPI report."));
    let anchor = review.session().unwrap().anchor;
    assert_eq!(review.resize(320.0), anchor);
    assert_eq!(review.session().unwrap().height, 320.0);
}

/// A credential store that waits, on any call about the "slow" profile, until the test lets it
/// go, as the Secret Service does while it asks the user to unlock the keyring.
struct Waiting {
    saved: secrets::FakeSecrets,
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Waiting {
    fn wait_if_slow(&self, account: &str) {
        if account.ends_with("slow") {
            let _ = self.entered.lock().unwrap().send(());
            let _ = self.release.lock().unwrap().recv();
        }
    }
}

impl Secrets for Waiting {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        self.wait_if_slow(account);
        self.saved.get(account)
    }
    fn set(&self, kind: ProviderKind, profile_id: &str, key: &str) -> Result<(), String> {
        self.wait_if_slow(&secrets::account(kind, profile_id));
        self.saved.set(kind, profile_id, key)
    }
    fn delete_entry(&self, service: &str, account: &str) -> Result<bool, String> {
        self.saved.delete_entry(service, account)
    }
}

fn waiting() -> (Waiting, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered, on_entry) = std::sync::mpsc::channel();
    let (release, on_release) = std::sync::mpsc::channel();
    let store = Waiting { saved: Default::default(), entered: Mutex::new(entered), release: Mutex::new(on_release) };
    (store, on_entry, release)
}

/// Runs `read` on a thread of its own and fails unless it finishes within two seconds. The
/// thread isn't scoped, so a read that waits fails the test instead of hanging it.
fn at_once<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> T {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(read()));
    receive.recv_timeout(Duration::from_secs(2)).expect("the read waited for the credential store")
}

/// The main thread reads the settings and the key in use, for a review or a shortcut check,
/// while Settings saves another key, which the credential store may hold until it's unlocked.
#[test]
fn settings_and_a_key_already_read_come_at_once_while_a_key_is_saved() {
    let dir = std::env::temp_dir().join(format!("supereditr-waiting-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(AppState::new(dir.join("settings.json")));
    let (store, on_entry, release) = waiting();
    let store = Arc::new(store);
    state.set_cached_key(ProviderKind::OpenAi, "fast", Some("sk-proj-0123456789".into()));
    let before = state.read_settings(|_, revision| revision);
    let saving = {
        let (state, store) = (state.clone(), store.clone());
        std::thread::spawn(move || {
            state.update_provider_config(None, |_, config| {
                config.providers.push(ProviderProfile::new(ProviderKind::OpenAi));
                state.write_key(&*store, ProviderKind::OpenAi, "slow", Some("sk-proj-9876543210".into()))
            })
        })
    };
    on_entry.recv().unwrap();
    let reader = state.clone();
    let seen = at_once(move || reader.read_settings(|s, r| (s.config.providers.len(), r)));
    assert_eq!(seen, (0, before), "the settings from before the save");
    let (reader, cached) = (state.clone(), store.clone());
    let key = at_once(move || reader.read_key(&*cached, ProviderKind::OpenAi, "fast"));
    assert_eq!(key.unwrap().as_deref(), Some("sk-proj-0123456789"));
    release.send(()).unwrap();
    saving.join().unwrap().unwrap();
    let seen = state.read_settings(|s, r| (s.config.providers.len(), r));
    assert_eq!(seen, (1, before + 1), "a read after the save sees it");
    let key = state.read_key(&*store, ProviderKind::OpenAi, "slow").unwrap();
    assert_eq!(key.as_deref(), Some("sk-proj-9876543210"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key not read yet waits on the store; one already read doesn't wait behind it.
#[test]
fn a_key_already_read_comes_at_once_while_another_is_read() {
    let state = Arc::new(AppState::new(std::env::temp_dir().join("supereditr-waiting-read/settings.json")));
    let (store, on_entry, release) = waiting();
    store.saved.set(ProviderKind::OpenAi, "slow", "sk-proj-1111111111").unwrap();
    let store = Arc::new(store);
    state.set_cached_key(ProviderKind::OpenAi, "fast", Some("sk-proj-0123456789".into()));
    let reading = {
        let (state, store) = (state.clone(), store.clone());
        std::thread::spawn(move || state.read_key(&*store, ProviderKind::OpenAi, "slow"))
    };
    on_entry.recv().unwrap();
    let (reader, cached) = (state.clone(), store.clone());
    let key = at_once(move || reader.read_key(&*cached, ProviderKind::OpenAi, "fast"));
    assert_eq!(key.unwrap().as_deref(), Some("sk-proj-0123456789"));
    // A save that finishes while the read waits wins over what the read finds.
    let writer = state.clone();
    let saved = at_once(move || {
        let other = secrets::FakeSecrets::default();
        writer.write_key(&other, ProviderKind::OpenAi, "slow", Some("sk-proj-2222222222".into()))
    });
    assert!(saved.is_ok());
    release.send(()).unwrap();
    assert_eq!(reading.join().unwrap().unwrap().as_deref(), Some("sk-proj-2222222222"));
    let key = state.read_key(&*store, ProviderKind::OpenAi, "slow").unwrap();
    assert_eq!(key.as_deref(), Some("sk-proj-2222222222"));
}
