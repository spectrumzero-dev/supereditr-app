use crate::platform::{Capture, QuickFix, Rect};
use crate::secrets::{self, CredentialStore, Secrets};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use supereditr_core::config::{ConfigFile, LoadStatus};
use supereditr_core::detect::Candidate;
use supereditr_core::provider::{ProviderKind, ProviderProfile};
use supereditr_core::{Config, Engine};

pub struct AppState {
    /// Taken only to change the settings (see [`AppState::write_settings`]). A provider change
    /// holds it while the credential store saves a key, which can wait for the user to unlock it.
    settings: RwLock<ConfigFile>,
    /// The settings as last committed, with their revision, which every read uses: a read never
    /// waits for a change in progress, so the main thread can't wait on the credential store through
    /// this lock. A read during a change sees the settings from just before it.
    committed: Mutex<Arc<Committed>>,
    pub config_path: PathBuf,
    pub engine: Engine,
    /// The review or notice on screen, and the quiet period after a fix.
    ///
    /// The main thread takes this lock: `review::on_review_hotkey`, run there by the global shortcut
    /// and the tray menu, takes it to hand the keys to an automatic review, and so do the
    /// synchronous commands (`dismiss`, `focus_overlay`, `resize_overlay`). Whoever holds it
    /// therefore holds up the main thread, so it is held only to read or change `ReviewState`.
    ///
    /// While holding it, never `.await`, never emit, never wait for the main thread (it may be
    /// waiting for this lock), and never make a platform call that can wait on another app, except
    /// `follow`'s reads of the watched window. It isn't reentrant: never call anything that takes it, such as
    /// `follow::hold_for_click`, `follow::gesture_ended` or `review::dismiss`. A review that ends is
    /// handed back by `ReviewState` and dropped after the lock, as dropping it stops watching its
    /// window through the platform.
    pub review: Mutex<ReviewState>,
    pub next_id: AtomicU64,
    /// Results of the last account scan, keys included, until the user picks one.
    pub candidates: Mutex<Vec<Candidate>>,
    /// API keys read from the keychain, cached so a review never waits on Keychain Services. Held
    /// only to look up or change an entry, never across a call to the credential store, so a key
    /// already read is there at once while another is still being read or saved.
    keys: Mutex<HashMap<String, Option<String>>>,
    /// Held across a key's save to the credential store and its cache entry, so saves of one key
    /// finish in the order they started.
    saving_key: Mutex<()>,
    pub paused: AtomicBool,
    /// Counts the selection watcher's events, so a review about to start can tell that a newer
    /// event replaced it. Lock-free: every keystroke and click in another app counts it on.
    pub watch_generation: AtomicU64,
    /// The last finished review, which reopening the panel on the same selection shows again.
    pub last_review: crate::last_review::Memory,
    /// Counts saves of the settings, so Settings' save of a copy read before another save (the menu
    /// bar's "Turn off in …", the panel's "Always keep") can be refused instead of undoing it.
    revision: AtomicU64,
    /// Records the latest provider choice, even when its check fails or it just reaffirms local review.
    /// Updated and checked under the configuration write lock.
    provider_choice: AtomicU64,
}

struct Committed {
    settings: ConfigFile,
    revision: u64,
}

/// The settings, taken to change them. Dropped, it commits them for readers before it unlocks, so
/// a read after the change has finished sees it.
struct SettingsWrite<'a> {
    state: &'a AppState,
    settings: std::sync::RwLockWriteGuard<'a, ConfigFile>,
}

impl std::ops::Deref for SettingsWrite<'_> {
    type Target = ConfigFile;
    fn deref(&self) -> &ConfigFile {
        &self.settings
    }
}

impl std::ops::DerefMut for SettingsWrite<'_> {
    fn deref_mut(&mut self) -> &mut ConfigFile {
        &mut self.settings
    }
}

impl Drop for SettingsWrite<'_> {
    fn drop(&mut self) {
        let committed =
            Committed { settings: self.settings.clone(), revision: self.state.revision.load(Ordering::Relaxed) };
        *self.state.committed.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(committed);
    }
}

pub struct Session {
    pub id: u64,
    pub capture: Capture,
    /// A review the user opened (or switched to the keyboard): the panel takes the review keys.
    pub keyboard: bool,
    pub anchor: Option<Rect>,
    pub height: f64,
    /// The engine's latest run for the review, which `cancel` stops.
    pub task: Option<Task>,
    /// The number of the latest run the panel asked for: 0 for the one the session starts with,
    /// then one more for each run the panel asks for. Its engine events carry it.
    pub run: u64,
    /// The latest run is a plain proofread (no other style, no instruction), which is applied in
    /// place where the app allows it.
    pub proofread: bool,
    /// The window the text is in, which the panel follows; dropping it stops watching that window.
    pub following: Option<crate::follow::Following>,
}

impl Session {
    pub fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Work running for a review on a task of its own, such as the engine's run. Dropping it leaves the
/// work running; `abort` stops it.
pub struct Task(Box<dyn FnOnce() + Send>);

impl Task {
    /// The task that `abort` stops.
    pub fn new(abort: impl FnOnce() + Send + 'static) -> Self {
        Self(Box::new(abort))
    }

    pub fn abort(self) {
        (self.0)()
    }
}

/// How long after a fix is written into an app its own selection changes are ignored.
pub const QUIET: Duration = Duration::from_millis(800);

/// What is on screen for a review, and the rules for changing it. It sits behind one lock
/// (`AppState::review`); each method changes only this data and returns what the caller does once
/// the lock is released, such as dropping the review that ended, which stops watching its window.
pub struct ReviewState {
    session: Option<Session>,
    quick_fix: Option<Arc<QuickFix>>,
    /// A standalone notice (no review) is on screen.
    notice: bool,
    /// Selection events are ignored until this moment (just after we replaced text).
    quiet_until: Instant,
}

/// What `ReviewState::dismiss` asks of the caller. Only ever a return value, so its size is no cost.
#[allow(clippy::large_enum_variant)]
pub enum Dismissal {
    /// The review asked about has ended, or another replaced it: nothing closes.
    NotCurrent,
    /// The panel closes. Holds the review that ended, if one was showing, to drop after the lock.
    Close(Option<Session>),
}

/// A review the user accepted, for writing its text back into the app.
pub struct Applying {
    pub capture: Capture,
    /// The latest run is a plain proofread (`Session::proofread`).
    pub proofread: bool,
    /// The review's watch on its window, which ends now: to drop after the lock.
    pub following: Option<crate::follow::Following>,
}

impl ReviewState {
    pub fn new(now: Instant) -> Self {
        Self { session: None, quick_fix: None, notice: false, quiet_until: now }
    }

    pub fn start_quick_fix(&mut self, deadline: Instant) -> Arc<QuickFix> {
        self.cancel_quick_fix();
        let run = Arc::new(QuickFix::new(deadline));
        self.quick_fix = Some(run.clone());
        run
    }

    pub fn finish_quick_fix(&mut self, run: &Arc<QuickFix>) {
        self.quick_fix.take_if(|current| Arc::ptr_eq(current, run));
    }

    pub fn cancel_quick_fix(&mut self) {
        if let Some(run) = self.quick_fix.take() {
            run.cancel();
        }
    }

    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    pub fn session_mut(&mut self) -> Option<&mut Session> {
        self.session.as_mut()
    }

    /// The review numbered `id`, if it is still the one showing.
    pub fn current(&self, id: u64) -> Option<&Session> {
        self.session.as_ref().filter(|s| s.id == id)
    }

    pub fn current_mut(&mut self, id: u64) -> Option<&mut Session> {
        self.session.as_mut().filter(|s| s.id == id)
    }

    /// Opens `session`, replacing any review or notice showing. Returns the review it replaced,
    /// cancelled.
    pub fn begin(&mut self, session: Session) -> Option<Session> {
        let old = self.take_cancelled();
        self.notice = false;
        self.session = Some(session);
        old
    }

    /// A standalone notice replaces whatever is showing. Returns the review it replaced, cancelled.
    pub fn show_notice(&mut self) -> Option<Session> {
        let old = self.take_cancelled();
        self.notice = true;
        old
    }

    /// The panel asks for run number `run` of review `id`. Returns the review, its earlier run
    /// cancelled, when the run is current; None when the review has ended or a later run was
    /// asked for already.
    pub fn start_run(&mut self, id: u64, run: u64, proofread: bool) -> Option<&mut Session> {
        let current = self.session.as_mut().filter(|s| s.id == id && run >= s.run)?;
        current.cancel();
        current.run = run;
        current.proofread = proofread;
        Some(current)
    }

    /// The user accepted review `id`: its run stops and the panel closes for good, though the review
    /// stays until the text is written (`end`). None when the review has ended.
    pub fn apply(&mut self, id: u64) -> Option<Applying> {
        if self.current(id).is_some() {
            self.cancel_quick_fix();
        }
        let current = self.current_mut(id)?;
        current.cancel();
        Some(Applying {
            capture: current.capture.clone(),
            proofread: current.proofread,
            following: current.following.take(),
        })
    }

    /// Review `id`'s text has been written (or wasn't): it ends, as it is. A review that began
    /// meanwhile stays. Returns the review that ended, if `id` was still the one showing.
    pub fn end(&mut self, id: u64) -> Option<Session> {
        self.session.take_if(|s| s.id == id)
    }

    /// Review `id` comes back after a replacement that didn't write, and takes the keys. Swaps
    /// `following` in, leaving the review's earlier one there to drop after the lock; on false the
    /// review has ended, and `following` is left as it was.
    pub fn reopen(&mut self, id: u64, following: &mut Option<crate::follow::Following>) -> bool {
        let Some(current) = self.current_mut(id) else { return false };
        std::mem::swap(&mut current.following, following);
        current.keyboard = true;
        true
    }

    /// Closes the panel: review `id`, or with None whatever is showing.
    pub fn dismiss(&mut self, id: Option<u64>) -> Dismissal {
        if id.is_some() && self.session.as_ref().map(|s| s.id) != id {
            return Dismissal::NotCurrent;
        }
        self.cancel_quick_fix();
        let ended = self.take_cancelled();
        self.notice = false;
        Dismissal::Close(ended)
    }

    /// The panel takes the keys. Returns the review's number when it was an automatic one until now.
    pub fn take_keyboard(&mut self) -> Option<u64> {
        let current = self.session.as_mut()?;
        let was_automatic = !current.keyboard;
        current.keyboard = true;
        was_automatic.then_some(current.id)
    }

    /// The panel's content is `height` tall. Returns where the review's selection is, if known.
    pub fn resize(&mut self, height: f64) -> Option<Rect> {
        let current = self.session.as_mut()?;
        current.height = height;
        current.anchor
    }

    /// A fix is being written into the app: its own selection changes are ignored for `QUIET`.
    pub fn start_quiet(&mut self, now: Instant) {
        self.quiet_until = now + QUIET;
    }

    pub fn is_quiet(&self, now: Instant) -> bool {
        now < self.quiet_until
    }

    /// A review or a notice is on screen.
    pub fn showing(&self) -> bool {
        self.session.is_some() || self.notice
    }

    pub fn notice_visible(&self) -> bool {
        self.notice
    }

    /// Whether typing or a click in another app closes what is showing (unless it was a click on
    /// the reviewed window): not during the quiet period after a fix.
    pub fn closes_on_interaction(&self, now: Instant) -> bool {
        self.showing() && !self.is_quiet(now)
    }

    /// The process whose text the review showing is of.
    pub fn reviewed_pid(&self) -> Option<i32> {
        self.session.as_ref().map(|s| s.capture.pid)
    }

    /// A review that has the keys is showing, which a new selection never replaces.
    pub fn keyboard_review_open(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.keyboard)
    }

    /// The automatic suggestion showing, which hasn't been given the keys: its number.
    pub fn automatic_review(&self) -> Option<u64> {
        self.session.as_ref().filter(|s| !s.keyboard).map(|s| s.id)
    }

    /// The review showing is of exactly `text`.
    pub fn is_showing_text(&self, text: &str) -> bool {
        self.session.as_ref().is_some_and(|s| s.capture.text == text)
    }

    fn take_cancelled(&mut self) -> Option<Session> {
        let mut old = self.session.take()?;
        old.cancel();
        Some(old)
    }
}

impl AppState {
    #[cfg(test)]
    pub fn new(config_path: PathBuf) -> Self {
        let settings = ConfigFile::load(&config_path);
        Self::with_settings(config_path, settings)
    }

    pub fn with_settings(config_path: PathBuf, settings: ConfigFile) -> Self {
        let config = &settings.config;
        crate::platform::set_trace(config.diagnostic_log);
        let engine = Engine::default();
        let committed = Mutex::new(Arc::new(Committed { settings: settings.clone(), revision: 0 }));
        Self {
            settings: RwLock::new(settings),
            committed,
            config_path,
            engine,
            review: Mutex::new(ReviewState::new(Instant::now())),
            next_id: AtomicU64::new(1),
            candidates: Mutex::new(Vec::new()),
            keys: Mutex::new(HashMap::new()),
            saving_key: Mutex::new(()),
            paused: AtomicBool::new(false),
            watch_generation: AtomicU64::new(0),
            last_review: Default::default(),
            revision: AtomicU64::new(0),
            provider_choice: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> Config {
        self.read_settings(|settings, _| settings.config.clone())
    }

    /// Reads the settings last committed (see [`AppState::committed`]).
    pub fn read_settings<T>(&self, read: impl FnOnce(&ConfigFile, u64) -> T) -> T {
        let committed = self.committed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        read(&committed.settings, committed.revision)
    }

    /// Takes the settings to change them, committing them for readers when dropped.
    fn write_settings(&self) -> SettingsWrite<'_> {
        SettingsWrite { state: self, settings: self.settings.write().unwrap() }
    }

    pub fn allow_startup_settings_changes(&self) -> bool {
        self.read_settings(|settings, _| matches!(settings.status(), LoadStatus::Missing | LoadStatus::Clean))
    }

    /// Rereads a file the user may have repaired, invalidating saves based on the previous copy.
    pub fn retry_settings(&self, load: impl FnOnce() -> ConfigFile) -> (Config, Config) {
        let mut settings = self.write_settings();
        let previous = settings.config.clone();
        *settings = load();
        self.provider_choice.fetch_add(1, Ordering::Relaxed);
        self.watch_generation.fetch_add(1, Ordering::Relaxed);
        self.config_changed(&settings.config);
        (previous, settings.config.clone())
    }

    pub fn exclusions_safe(&self) -> bool {
        self.read_settings(|settings, _| settings.exclusions_safe)
    }

    pub fn automatic_enabled(&self) -> bool {
        self.read_settings(|settings, _| settings.exclusions_safe && settings.config.auto_popup)
    }

    #[cfg(test)]
    pub fn edit_config_for_test(&self, edit: impl FnOnce(&mut Config)) {
        edit(&mut self.write_settings().config);
    }

    pub fn next_session_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn key_for(&self, kind: ProviderKind, profile_id: &str) -> Option<String> {
        self.read_key(&CredentialStore, kind, profile_id).ok().flatten()
    }

    pub fn read_key(
        &self,
        store: &dyn Secrets,
        kind: ProviderKind,
        profile_id: &str,
    ) -> Result<Option<String>, String> {
        let account = secrets::account(kind, profile_id);
        if let Some(key) = self.keys.lock().unwrap().get(&account) {
            return Ok(key.clone());
        }
        let key = store.get(&account)?;
        // A save that finished meanwhile has cached the newer key: that one stays.
        Ok(self.keys.lock().unwrap().entry(account).or_insert(key).clone())
    }

    #[cfg(test)]
    pub fn set_cached_key(&self, kind: ProviderKind, profile_id: &str, key: Option<String>) {
        self.keys.lock().unwrap().insert(secrets::account(kind, profile_id), key);
        self.last_review.forget();
    }

    /// Updates the store and cache together. Call within a provider configuration update, so
    /// a check or removal cannot commit against a different key.
    pub fn write_key(
        &self,
        store: &dyn Secrets,
        kind: ProviderKind,
        profile_id: &str,
        key: Option<String>,
    ) -> Result<(), String> {
        let account = secrets::account(kind, profile_id);
        let _one_at_a_time = self.saving_key.lock().unwrap_or_else(|e| e.into_inner());
        let result = match &key {
            Some(key) => store.set(kind, profile_id, key),
            None => store.delete(kind, profile_id).map(|_| ()),
        };
        let mut keys = self.keys.lock().unwrap();
        if result.is_ok() {
            keys.insert(account, key);
        } else {
            // An alias deletion can fail after the current key has already been removed.
            keys.remove(&account);
        }
        self.last_review.forget();
        result
    }

    /// The active provider with its API key attached, ready for a request. A refused read of a
    /// required key keeps reviews local and the status can report the failure.
    pub fn active_profile(&self) -> Option<ProviderProfile> {
        self.review_config().1
    }

    /// The active profile's settings, independent of credential store availability.
    pub fn configured_profile(&self) -> Option<ProviderProfile> {
        self.read_settings(|settings, _| Self::safe_active_profile(settings).cloned())
    }

    /// The review settings and the destination chosen by the same settings snapshot.
    pub fn review_config(&self) -> (Config, Option<ProviderProfile>, bool) {
        // The credential store may wait for the user. Read the current settings again afterwards.
        let checked = self.configured_profile().and_then(|profile| {
            let key = self.profile_key(&profile).ok()?;
            Some((profile, key))
        });
        self.read_settings(|settings, _| {
            let profile = checked.and_then(|(mut profile, key)| {
                if Self::safe_active_profile(settings) != Some(&profile) {
                    return None;
                }
                profile.api_key = key;
                Some(profile)
            });
            (settings.config.clone(), profile, settings.exclusions_safe)
        })
    }

    fn safe_active_profile(settings: &ConfigFile) -> Option<&ProviderProfile> {
        settings.destination_safe.then(|| settings.config.active_profile()).flatten()
    }

    pub fn profile(&self, id: &str) -> Result<Option<ProviderProfile>, String> {
        let Some(mut profile) =
            self.read_settings(|settings, _| settings.config.providers.iter().find(|p| p.id == id).cloned())
        else {
            return Ok(None);
        };
        profile.api_key = self.profile_key(&profile)?;
        Ok(Some(profile))
    }

    pub fn profile_key(&self, profile: &ProviderProfile) -> Result<Option<String>, String> {
        self.profile_key_from(&CredentialStore, profile)
    }

    fn profile_key_from(&self, store: &dyn Secrets, profile: &ProviderProfile) -> Result<Option<String>, String> {
        if !secrets::can_store_key(profile.kind) {
            return Ok(None);
        }
        match self.read_key(store, profile.kind, &profile.id) {
            // An OpenAI-compatible server can accept requests without a key, even when the
            // credential store cannot confirm whether a key is present.
            Err(_) if !profile.kind.needs_key() => Ok(None),
            result => result,
        }
    }

    pub fn begin_provider_choice(&self) -> u64 {
        let _current = self.write_settings();
        self.provider_choice.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn use_builtin_provider(&self) -> Result<(), String> {
        let mut current = self.write_settings();
        self.provider_choice.fetch_add(1, Ordering::Relaxed);
        current.check_source(&self.config_path).map_err(|e| e.to_string())?;
        let mut config = current.config.clone();
        if config.active_provider.take().is_some() || !current.destination_safe {
            current.save_destination_choice(&self.config_path, config).map_err(|e| e.to_string())?;
            self.config_changed(&current.config);
        }
        Ok(())
    }

    /// Updates providers in the current settings. The check and the save share the lock with
    /// new choices, credential updates and unrelated settings saves.
    pub fn update_provider_config<T>(
        &self,
        choice: Option<u64>,
        update: impl FnOnce(&ConfigFile, &mut Config) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut current = self.write_settings();
        if choice.is_some_and(|choice| choice != self.provider_choice.load(Ordering::Relaxed)) {
            return Err("A newer AI choice replaced this one.".into());
        }
        if !current.providers_editable() {
            return Err("Repair the providers in the settings file and retry loading it.".into());
        }
        current.check_source(&self.config_path).map_err(|e| e.to_string())?;
        let mut config = current.config.clone();
        let result = update(&current, &mut config)?;
        if config.providers != current.config.providers || config.active_provider != current.config.active_provider {
            current.save(&self.config_path, config).map_err(|e| e.to_string())?;
            self.config_changed(&current.config);
        }
        Ok(result)
    }

    /// The settings, and the revision they were saved at.
    #[cfg(test)]
    pub fn config_at_revision(&self) -> (Config, u64) {
        self.read_settings(|settings, revision| (settings.config.clone(), revision))
    }

    #[cfg(test)]
    pub fn save_config(&self, config: Config) -> std::io::Result<()> {
        self.save_config_based_on(config, None).map(|_| ())
    }

    /// Saves, unless `revision` is given and the settings have been saved since then. Returns the
    /// new revision, or None when the save was refused.
    #[cfg(test)]
    pub fn save_config_based_on(&self, config: Config, revision: Option<u64>) -> std::io::Result<Option<u64>> {
        self.update_config(revision, |_, next| {
            *next = config;
            Some(())
        })
        .map(|saved| saved.map(|(revision, ())| revision))
    }

    /// Applies an edit to the current copy and commits it under the lock. Returning None from
    /// the edit skips persistence, for a change that no longer needs to be made.
    pub fn update_config<T>(
        &self,
        revision: Option<u64>,
        update: impl FnOnce(&ConfigFile, &mut Config) -> Option<T>,
    ) -> std::io::Result<Option<(u64, T)>> {
        // The revision changes only under this lock, so nothing can save between check and write.
        let mut current = self.write_settings();
        if revision.is_some_and(|r| r != self.revision.load(Ordering::Relaxed)) {
            return Ok(None);
        }
        let mut config = current.config.clone();
        let Some(value) = update(&current, &mut config) else { return Ok(None) };
        let changed_choice = config.active_provider != current.config.active_provider;
        current.save(&self.config_path, config)?;
        if changed_choice {
            self.provider_choice.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Some((self.config_changed(&current.config), value)))
    }

    fn config_changed(&self, config: &Config) -> u64 {
        crate::platform::set_trace(config.diagnostic_log);
        // Apps report selections to SuperEditr only while automatic suggestions are on.
        #[cfg(any(target_os = "linux", windows))]
        crate::platform::watch_selections(config.auto_popup);
        // Any setting may change what a review would say: the AI, its model, the styles, the word
        // list. The next review asks afresh.
        self.last_review.forget();
        self.revision.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[cfg(test)]
mod tests {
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
        let store =
            Waiting { saved: Default::default(), entered: Mutex::new(entered), release: Mutex::new(on_release) };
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
}
