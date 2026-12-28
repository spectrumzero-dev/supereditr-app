//! User settings, stored as JSON in the platform's app-config directory.
//! API keys are never part of this file; the app keeps them in the OS keychain.

use crate::prompts::{Preset, builtin_presets};
use crate::provider::ProviderProfile;
use serde::{Deserialize, Serialize};

mod persistence;
pub use persistence::{ConfigFile, LoadStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct Hotkeys {
    /// Opens the overlay for the current selection.
    pub review: String,
    /// Applies `Config::quick_fix_preset` to the selection immediately, without showing suggestions.
    pub quick_fix: String,
}

/// Apps where SuperEditr never reads text: password managers, and terminals, whose output reads
/// like text and where pasting a revision would run it as input. macOS bundle IDs.
#[cfg(not(any(target_os = "linux", windows)))]
const DEFAULT_EXCLUSIONS: &[&str] = &[
    "com.1password.1password",
    "com.nordsec.nordpass",
    "com.bitwarden.desktop",
    "com.apple.keychainaccess",
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.cmuxterm.app",
    "dev.warp.Warp-Stable",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "com.github.wez.wezterm",
    "com.apple.Passwords",
    "org.keepassxc.keepassxc",
    "com.agilebits.onepassword7",
    "com.dashlane.dashlanephonefinal",
    "me.proton.pass.electron",
    "me.proton.pass.catalyst",
    "in.sinew.Enpass-Desktop",
    "com.markmcguill.strongbox",
    "co.zeit.hyper",
    "org.tabby",
];

/// The terminals among the default exclusions.
#[cfg(not(any(target_os = "linux", windows)))]
const TERMINALS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.cmuxterm.app",
    "dev.warp.Warp-Stable",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "com.github.wez.wezterm",
    "co.zeit.hyper",
    "org.tabby",
];

/// On Linux, apps are known by their Wayland app ID (Hyprland's window class).
#[cfg(target_os = "linux")]
const DEFAULT_EXCLUSIONS: &[&str] = &[
    "1Password",
    "Bitwarden",
    "org.keepassxc.KeePassXC",
    "org.gnome.seahorse.Application",
    "foot",
    "Alacritty",
    "com.mitchellh.ghostty",
    "kitty",
    "org.wezfurlong.wezterm",
    "org.gnome.Ptyxis",
    "org.kde.konsole",
    "NordPass",
];

#[cfg(target_os = "linux")]
const TERMINALS: &[&str] = &[
    "foot",
    "Alacritty",
    "com.mitchellh.ghostty",
    "kitty",
    "org.wezfurlong.wezterm",
    "org.gnome.Ptyxis",
    "org.kde.konsole",
];

/// On Windows, apps are known by their program's file name, which Windows compares without case.
/// `conhost.exe` and `OpenConsole.exe` host the classic console; the shells are listed too, for a
/// console window that belongs to the shell itself.
#[cfg(windows)]
const DEFAULT_EXCLUSIONS: &[&str] = &[
    "1Password.exe",
    "Bitwarden.exe",
    "KeePassXC.exe",
    "KeePass.exe",
    "NordPass.exe",
    "WindowsTerminal.exe",
    "OpenConsole.exe",
    "conhost.exe",
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "mintty.exe",
    "ProtonPass.exe",
    "Hyper.exe",
    "Tabby.exe",
];

#[cfg(windows)]
const TERMINALS: &[&str] = &[
    "WindowsTerminal.exe",
    "OpenConsole.exe",
    "conhost.exe",
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "mintty.exe",
    "Hyper.exe",
    "Tabby.exe",
];

/// True for a terminal SuperEditr excludes by default.
pub fn is_terminal(bundle_id: &str) -> bool {
    TERMINALS.iter().any(|t| t.eq_ignore_ascii_case(bundle_id))
}

/// The defaults in the first release, before `offered_exclusions` was recorded.
#[cfg(not(any(target_os = "linux", windows)))]
fn first_default_exclusions() -> Vec<String> {
    DEFAULT_EXCLUSIONS[..6].iter().map(|s| s.to_string()).collect()
}

/// Every Linux and Windows release has recorded `offered_exclusions`.
#[cfg(any(target_os = "linux", windows))]
fn first_default_exclusions() -> Vec<String> {
    DEFAULT_EXCLUSIONS.iter().map(|s| s.to_string()).collect()
}

/// Hold ⌘ and press E twice. A single ⌘E still reaches the app, a moment later.
#[cfg(not(any(target_os = "linux", windows)))]
const REVIEW_SHORTCUT: &str = "Command+E Command+E";
#[cfg(not(any(target_os = "linux", windows)))]
const QUICK_FIX_SHORTCUT: &str = "Control+Alt+Shift+E";
/// The first default, replaced because ⌃⌥E clashes with other apps.
#[cfg(not(any(target_os = "linux", windows)))]
const OLD_REVIEW_SHORTCUT: &str = "Control+Alt+E";

/// Single chords: a double press needs a keyboard tap, which Wayland doesn't allow. Side by side,
/// and both free in Omarchy 4.0 and 4.5's own bindings (Super+Alt+Shift+E opens its email app).
#[cfg(target_os = "linux")]
const REVIEW_SHORTCUT: &str = "Super+Alt+E";
#[cfg(target_os = "linux")]
const QUICK_FIX_SHORTCUT: &str = "Super+Alt+R";
/// Earlier quick-fix defaults: Super+Ctrl+Alt+E, which Omarchy 4.5 binds to its world clock, and
/// Super+Ctrl+Alt+Shift+E, which replaced it briefly and was too many keys.
#[cfg(target_os = "linux")]
const SPARE_QUICK_FIX_SHORTCUT: &str = "Super+Alt+D";
#[cfg(target_os = "linux")]
const OLD_QUICK_FIX_SHORTCUTS: [&str; 2] = ["Super+Control+Alt+E", "Super+Control+Alt+Shift+E"];

/// A chord, since a double press needs a keyboard hook. Ctrl+Shift+F2 has the same key and label on
/// common layouts and is free in Windows and common apps, unlike the Windows key (the shell's),
/// Ctrl+Alt with a letter (AltGr on many layouts) or Ctrl+E (taken by Word and browsers). Quick fix
/// starts unbound.
#[cfg(windows)]
const REVIEW_SHORTCUT: &str = "Control+Shift+F2";
#[cfg(windows)]
const QUICK_FIX_SHORTCUT: &str = "";

/// Where the settings file keeps this OS's shortcuts. Each OS has its own key, so a settings file
/// synced from a Mac doesn't bring ⌘ shortcuts to Linux, and a save on one keeps the other's.
#[cfg(target_os = "linux")]
const HOTKEYS_KEY: &str = "linux_hotkeys";
#[cfg(windows)]
const HOTKEYS_KEY: &str = "windows_hotkeys";
#[cfg(not(any(target_os = "linux", windows)))]
const HOTKEYS_KEY: &str = "hotkeys";

impl Default for Hotkeys {
    fn default() -> Self {
        Self { review: REVIEW_SHORTCUT.into(), quick_fix: QUICK_FIX_SHORTCUT.into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct Config {
    pub providers: Vec<ProviderProfile>,
    pub active_provider: Option<String>,
    pub presets: Vec<Preset>,
    /// Built-in presets already added to `presets`, so a new built-in reaches existing settings
    /// once and one the user deleted stays deleted.
    #[serde(default)]
    pub offered_presets: Vec<String>,
    /// The preset a review opens with, by the shortcut or on its own.
    pub default_preset: String,
    /// The preset quick fix applies. Apart from `default_preset`, because quick fix normally
    /// replaces the text without showing what changed. Settings saved before it existed take
    /// their `default_preset`, which quick fix used then.
    pub quick_fix_preset: String,
    /// Standing guidance applied to every request ("I write for engineers; no em dashes").
    pub style_notes: String,
    /// English spelling convention, e.g. "American English".
    pub dialect: String,
    pub hotkeys: Hotkeys,
    /// Show suggestions automatically when text is selected in an editable field.
    pub auto_popup: bool,
    /// Minimum selection length (characters) for automatic suggestions.
    pub auto_min_chars: usize,
    /// Maximum selection length (characters) for automatic suggestions, so selecting a whole
    /// document doesn't start a review of it. The shortcut reviews a selection of any length.
    pub auto_max_chars: usize,
    /// With nothing selected, the review shortcut and quick fix select the sentence before the
    /// caret and review that. Automatic suggestions never do.
    pub select_sentence: bool,
    /// Apply a proofread by changing only the words it fixes, where the app allows it, so the
    /// formatting around them is kept. Off, every fix replaces the whole selection.
    pub keep_formatting: bool,
    /// Names, places, and terms to keep exactly as written: a word ("Rhyan") or a phrase
    /// ("1234 Glenmoor Ct"). See `words.rs`.
    pub words: Vec<String>,
    /// Bundle identifiers where SuperEditr never reads text.
    pub excluded_apps: Vec<String>,
    /// Default exclusions already added to `excluded_apps`, so a new default reaches existing
    /// settings once and one the user removed stays removed. Settings from before this field
    /// existed had seen the first defaults.
    #[serde(default = "first_default_exclusions")]
    pub offered_exclusions: Vec<String>,
    pub show_timing: bool,
    /// Show the panel's key tips in every review. Off, they show for the first few reviews, or
    /// until the author closes them.
    pub always_show_tips: bool,
    /// Keep capture.log, a local record of each selection read and write (app IDs, timings and
    /// lengths, never text), for diagnosing a problem in a particular app. Off unless turned on.
    pub diagnostic_log: bool,
    /// Opening at login has been turned on once, as the default. macOS keeps whether it's on now,
    /// so a user who turns it off afterwards keeps it off.
    pub offered_launch_at_login: bool,
    pub onboarded: bool,
}

/// Whether suggestions appear on their own by default: only where SuperEditr sees every selection.
/// Linux and Windows offer them (Settings → General, and the choice on Get Started), but they reach
/// only the fields the system's accessibility interface can read: on Linux, a web page or Electron
/// app started without accessibility, or a terminal, shows nothing until the shortcut is pressed; on
/// Windows, a field UI Automation can't read, or a page in a WebView2 window, which runs in a
/// process of its own.
const AUTO_POPUP: bool = cfg!(not(any(target_os = "linux", windows)));

impl Default for Config {
    fn default() -> Self {
        Self {
            providers: Vec::new(),
            active_provider: None,
            presets: builtin_presets(),
            offered_presets: builtin_presets().into_iter().map(|p| p.id).collect(),
            default_preset: "proofread".into(),
            quick_fix_preset: "proofread".into(),
            style_notes: String::new(),
            dialect: "American English".into(),
            hotkeys: Hotkeys::default(),
            // On Linux and Windows, only the shortcut starts a review unless the user chooses
            // otherwise (Linux only).
            auto_popup: AUTO_POPUP,
            auto_min_chars: 12,
            auto_max_chars: 2_000,
            select_sentence: true,
            keep_formatting: true,
            words: Vec::new(),
            excluded_apps: DEFAULT_EXCLUSIONS.iter().map(|s| s.to_string()).collect(),
            offered_exclusions: DEFAULT_EXCLUSIONS.iter().map(|s| s.to_string()).collect(),
            show_timing: true,
            always_show_tips: false,
            diagnostic_log: false,
            offered_launch_at_login: false,
            onboarded: false,
        }
    }
}

impl Config {
    fn migrate(&mut self) {
        self.merge_new_builtins();
        self.merge_new_exclusions();
        self.drop_builtin_ai();
        self.pin_official_addresses();
        #[cfg(not(any(target_os = "linux", windows)))]
        if self.hotkeys.review == OLD_REVIEW_SHORTCUT {
            self.hotkeys.review = REVIEW_SHORTCUT.into();
        }
        #[cfg(target_os = "linux")]
        if OLD_QUICK_FIX_SHORTCUTS.contains(&self.hotkeys.quick_fix.as_str()) {
            self.hotkeys.quick_fix = QUICK_FIX_SHORTCUT.into();
        }
        // Review could already be on Super+Alt+R, which its choices offered, with Quick fix moved
        // or defaulted to it: one key would then do both.
        #[cfg(target_os = "linux")]
        if self.hotkeys.quick_fix == QUICK_FIX_SHORTCUT && self.hotkeys.review == QUICK_FIX_SHORTCUT {
            self.hotkeys.quick_fix = SPARE_QUICK_FIX_SHORTCUT.into();
        }
    }

    /// Adds default exclusions introduced since these settings were saved.
    fn merge_new_exclusions(&mut self) {
        for app in DEFAULT_EXCLUSIONS {
            if !self.offered_exclusions.iter().any(|a| a == app) {
                self.offered_exclusions.push(app.to_string());
                if !self.is_excluded(app) {
                    self.excluded_apps.push(app.to_string());
                }
            }
        }
    }

    /// See `ProviderProfile::pin_official_address`.
    pub fn pin_official_addresses(&mut self) {
        self.providers.iter_mut().for_each(ProviderProfile::pin_official_address);
    }

    /// Apple Intelligence is built in rather than a provider the user adds; earlier versions listed
    /// it as one. Choosing it is now the same as choosing no other AI.
    fn drop_builtin_ai(&mut self) {
        let builtin: Vec<String> = self
            .providers
            .iter()
            .filter(|p| p.kind == crate::provider::ProviderKind::AppleIntelligence)
            .map(|p| p.id.clone())
            .collect();
        self.providers.retain(|p| !builtin.contains(&p.id));
        if self.active_provider.as_ref().is_some_and(|id| builtin.contains(id)) {
            self.active_provider = None;
        }
    }

    /// Adds built-in presets introduced after the user's settings were created, keeping edits and
    /// deletions. There is always at least one preset.
    fn merge_new_builtins(&mut self) {
        for builtin in builtin_presets() {
            if !self.offered_presets.contains(&builtin.id) {
                self.offered_presets.push(builtin.id.clone());
                if !self.presets.iter().any(|p| p.id == builtin.id) {
                    self.presets.push(builtin);
                }
            }
        }
        if self.presets.is_empty() {
            self.presets = builtin_presets();
        }
    }

    /// True when SuperEditr must never read text from this app.
    pub fn is_excluded(&self, bundle_id: &str) -> bool {
        !bundle_id.is_empty() && self.excluded_apps.iter().any(|b| b.eq_ignore_ascii_case(bundle_id))
    }

    /// Adds an app to `excluded_apps`, or removes it however its ID is capitalized there. Returns
    /// false when there was nothing to change.
    pub fn set_excluded(&mut self, bundle_id: &str, excluded: bool) -> bool {
        if bundle_id.is_empty() || self.is_excluded(bundle_id) == excluded {
            return false;
        }
        if excluded {
            self.excluded_apps.push(bundle_id.to_string());
        } else {
            self.excluded_apps.retain(|b| !b.eq_ignore_ascii_case(bundle_id));
        }
        true
    }

    pub fn active_profile(&self) -> Option<&ProviderProfile> {
        let id = self.active_provider.as_ref()?;
        self.providers.iter().find(|p| &p.id == id)
    }

    pub fn preset(&self, id: &str) -> Option<&Preset> {
        self.presets.iter().find(|p| p.id == id)
    }

    pub fn default_preset(&self) -> &Preset {
        self.preset(&self.default_preset).unwrap_or(&self.presets[0])
    }

    /// The preset quick fix applies: the chosen one, or Proofread when that was deleted. `None` when
    /// both are gone, because quick fix never picks a rewrite the user didn't choose.
    pub fn quick_fix_preset(&self) -> Option<&Preset> {
        self.preset(&self.quick_fix_preset).or_else(|| self.preset("proofread"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderKind;
    use std::path::Path;

    impl Config {
        fn load(path: &Path) -> Self {
            ConfigFile::load(path).config
        }

        fn save(&self, path: &Path) -> std::io::Result<()> {
            ConfigFile::load(path).save(path, self.clone())
        }
    }

    #[test]
    fn round_trips_and_keeps_user_edits() {
        let dir = std::env::temp_dir().join(format!("supereditr-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut config = Config::default();
        config.presets[0].instruction = "custom".into();
        // Settings from before built-ins were tracked, missing one added since.
        config.presets.retain(|p| p.id != "english");
        config.offered_presets.clear();
        let mut profile = ProviderProfile::new(ProviderKind::Anthropic);
        profile.api_key = Some("secret".into());
        config.providers.push(profile);
        config.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("secret"));
        let loaded = Config::load(&path);
        assert_eq!(loaded.presets[0].instruction, "custom");
        assert!(loaded.preset("english").is_some(), "new built-ins are merged back in");
        assert_eq!(loaded.providers[0].kind, ProviderKind::Anthropic);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn services_that_take_a_key_keep_their_published_address() {
        let dir = std::env::temp_dir().join(format!("supereditr-address-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut config = Config::default();
        for kind in [ProviderKind::Anthropic, ProviderKind::OpenAi, ProviderKind::Gemini, ProviderKind::Ollama] {
            let mut profile = ProviderProfile::new(kind);
            profile.base_url = "https://proxy.example/v1".into();
            config.providers.push(profile);
        }
        config.save(&path).unwrap();
        let loaded = Config::load(&path);
        for profile in &loaded.providers[..3] {
            assert_eq!(profile.base_url, profile.kind.default_base_url(), "{:?}", profile.kind);
        }
        assert_eq!(loaded.providers[3].base_url, "https://proxy.example/v1", "a local server's address is a setting");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn launch_at_login_is_offered_once() {
        assert!(!Config::default().offered_launch_at_login);
        let dir = std::env::temp_dir().join(format!("supereditr-login-{}", std::process::id()));
        let path = dir.join("config.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, r#"{"onboarded": true}"#).unwrap();
        let mut config = Config::load(&path);
        assert!(!config.offered_launch_at_login, "settings saved before the option existed haven't had it offered");
        config.offered_launch_at_login = true;
        config.save(&path).unwrap();
        assert!(Config::load(&path).offered_launch_at_login);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn diagnostic_log_is_off_unless_turned_on() {
        assert!(!Config::default().diagnostic_log);
        let dir = std::env::temp_dir().join(format!("supereditr-log-{}", std::process::id()));
        let path = dir.join("config.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, r#"{"onboarded": true}"#).unwrap();
        assert!(!Config::load(&path).diagnostic_log, "settings saved before the option existed keep no log");
        std::fs::write(&path, r#"{"diagnostic_log": true}"#).unwrap();
        assert!(Config::load(&path).diagnostic_log);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleted_presets_stay_deleted_but_one_always_remains() {
        let dir = std::env::temp_dir().join(format!("supereditr-presets-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut config = Config::default();
        config.presets.retain(|p| p.id == "proofread");
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).presets.len(), 1, "a deleted built-in isn't added back");
        config.presets.clear();
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).presets, builtin_presets(), "never zero presets");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    #[test]
    fn apple_intelligence_profiles_become_the_builtin_default() {
        let dir = std::env::temp_dir().join(format!("supereditr-builtin-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut config = Config::default();
        config.hotkeys.review = OLD_REVIEW_SHORTCUT.into();
        let apple = ProviderProfile::new(ProviderKind::AppleIntelligence);
        config.active_provider = Some(apple.id.clone());
        config.providers = vec![ProviderProfile::new(ProviderKind::Anthropic), apple];
        config.save(&path).unwrap();
        let loaded = Config::load(&path);
        assert_eq!(loaded.providers.len(), 1);
        assert_eq!(loaded.active_provider, None, "no other AI chosen, so Apple Intelligence reviews");
        assert_eq!(loaded.hotkeys.review, REVIEW_SHORTCUT, "the old default shortcut moves to the new one");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    #[test]
    fn new_default_exclusions_reach_existing_settings_once() {
        let dir = std::env::temp_dir().join(format!("supereditr-exclusions-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Saved by the first release, after the user removed iTerm from the list.
        let old = r#"{"excluded_apps": ["com.1password.1password", "com.nordsec.nordpass", "com.bitwarden.desktop",
            "com.apple.keychainaccess", "com.apple.Terminal"]}"#;
        std::fs::write(&path, old).unwrap();
        let mut loaded = Config::load(&path);
        assert!(loaded.is_excluded("com.cmuxterm.app"), "a new default is added");
        assert!(loaded.is_excluded("com.apple.Passwords"), "Apple's Passwords app is excluded");
        assert!(loaded.is_excluded("com.markmcguill.strongbox"), "a password manager added later");
        assert!(loaded.is_excluded("org.tabby"), "a terminal added later");
        assert!(!loaded.is_excluded("com.googlecode.iterm2"), "a removed first-release default stays removed");
        // Removing a new default is remembered too.
        loaded.excluded_apps.retain(|a| a != "com.cmuxterm.app");
        loaded.save(&path).unwrap();
        assert!(!Config::load(&path).is_excluded("com.cmuxterm.app"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    #[test]
    fn excludes_password_managers_and_terminals_by_default() {
        let config = Config::default();
        assert!(config.is_excluded("com.1password.1password"));
        assert!(config.is_excluded("COM.APPLE.TERMINAL"));
        assert!(config.is_excluded("com.cmuxterm.app"));
        assert!(!config.is_excluded("com.apple.TextEdit"));
        assert!(!config.is_excluded(""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_defaults_use_wayland_app_ids_and_single_chords() {
        let config = Config::default();
        assert!(config.is_excluded("foot"), "Omarchy's terminal");
        assert!(config.is_excluded("org.keepassxc.keepassxc"));
        assert!(!config.is_excluded("chromium"));
        assert!(is_terminal("FOOT"));
        assert!(!is_terminal("1Password"));
        assert_eq!(config.hotkeys.review, "Super+Alt+E");
        assert_eq!(config.hotkeys.quick_fix, "Super+Alt+R");
        assert!(!config.auto_popup, "automatic suggestions start off on Linux, until the user chooses them");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_old_linux_quick_fix_default_moves_to_the_new_one() {
        let dir = std::env::temp_dir().join(format!("supereditr-quick-fix-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        let saved = |quick_fix: &str| {
            std::fs::write(
                &path,
                format!(r#"{{"linux_hotkeys": {{"review": "Super+Alt+W", "quick_fix": "{quick_fix}"}}}}"#),
            )
            .unwrap();
            Config::load(&path).hotkeys
        };
        let moved = saved("Super+Control+Alt+E");
        assert_eq!(moved.quick_fix, "Super+Alt+R", "Omarchy 4.5 binds the first default");
        assert_eq!(moved.review, "Super+Alt+W", "the review shortcut is left as it is");
        assert_eq!(saved("Super+Control+Alt+Shift+E").quick_fix, "Super+Alt+R", "the brief second default moves too");
        std::fs::write(&path, r#"{"linux_hotkeys": {"review": "Super+Alt+R", "quick_fix": "Super+Control+Alt+E"}}"#)
            .unwrap();
        let hotkeys = Config::load(&path).hotkeys;
        assert_eq!(
            (hotkeys.review.as_str(), hotkeys.quick_fix.as_str()),
            ("Super+Alt+R", "Super+Alt+D"),
            "never one key for both"
        );
        std::fs::write(&path, r#"{"linux_hotkeys": {"review": "Super+Alt+R"}}"#).unwrap();
        assert_eq!(Config::load(&path).hotkeys.quick_fix, "Super+Alt+D", "nor when Quick fix takes the default");
        std::fs::write(&path, r#"{"linux_hotkeys": {"review": "Super+Alt+R", "quick_fix": ""}}"#).unwrap();
        assert_eq!(Config::load(&path).hotkeys.quick_fix, "", "Quick fix turned off stays off");
        assert_eq!(saved("Super+Control+Alt+P").quick_fix, "Super+Control+Alt+P", "a chosen key stays");
        assert_eq!(saved("").quick_fix, "", "a quick fix turned off stays off");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_defaults_use_program_names_and_a_chord() {
        let config = Config::default();
        assert!(config.is_excluded("WindowsTerminal.exe"));
        assert!(config.is_excluded("keepassxc.EXE"), "Windows file names ignore case");
        assert!(!config.is_excluded("notepad.exe"));
        assert!(is_terminal("CMD.EXE"));
        assert!(is_terminal("tabby.exe"));
        assert!(!is_terminal("1Password.exe"));
        assert!(!is_terminal("ProtonPass.exe"));
        assert_eq!(config.hotkeys.review, "Control+Shift+F2");
        assert_eq!(config.hotkeys.quick_fix, "", "quick fix starts unbound");
        assert!(!config.auto_popup, "automatic suggestions start off on Windows, until the user chooses them");
    }

    #[test]
    fn each_os_keeps_its_own_shortcuts_in_a_shared_settings_file() {
        let dir = std::env::temp_dir().join(format!("supereditr-hotkeys-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Saved on the other OS, with that OS's shortcuts.
        let other = if HOTKEYS_KEY == "hotkeys" { "linux_hotkeys" } else { "hotkeys" };
        std::fs::write(
            &path,
            format!(
                r#"{{"{other}": {{"review": "Brynlee+Q", "quick_fix": "Kyndal+Q"}}, "dialect": "British English"}}"#
            ),
        )
        .unwrap();
        let mut config = Config::load(&path);
        assert_eq!(config.dialect, "British English");
        assert_eq!(config.hotkeys.review, Hotkeys::default().review, "another OS's shortcuts never apply here");

        config.hotkeys.review = "Rhyan+R".into();
        config.save(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved[HOTKEYS_KEY]["review"], "Rhyan+R");
        assert_eq!(saved[other]["review"], "Brynlee+Q", "the other OS's shortcuts are kept");
        assert_eq!(Config::load(&path).hotkeys.review, "Rhyan+R");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_terminal_is_excluded_by_default() {
        let config = Config::default();
        assert!(TERMINALS.iter().all(|t| config.is_excluded(t)));
        assert!(TERMINALS.iter().all(|t| is_terminal(&t.to_uppercase())));
        assert!(!is_terminal(DEFAULT_EXCLUSIONS[0]), "a password manager isn't a terminal");
        assert!(!is_terminal(""));
    }

    #[test]
    fn set_excluded_adds_and_removes_an_app() {
        let mut config = Config::default();
        assert!(config.set_excluded("com.apple.TextEdit", true));
        assert!(config.is_excluded("com.apple.TextEdit"));
        assert!(!config.set_excluded("com.apple.textedit", true), "already excluded, whatever the case");
        assert_eq!(config.excluded_apps.iter().filter(|a| a.eq_ignore_ascii_case("com.apple.TextEdit")).count(), 1);

        config.excluded_apps.push("COM.APPLE.TEXTEDIT".into());
        assert!(config.set_excluded("com.apple.TextEdit", false));
        assert!(!config.is_excluded("com.apple.TextEdit"), "every spelling is removed");
        assert!(!config.set_excluded("com.apple.TextEdit", false));
        assert!(config.is_excluded(DEFAULT_EXCLUSIONS[0]), "other apps stay excluded");

        assert!(!config.set_excluded("", true), "an app without a bundle ID can't be listed");
        assert!(!config.excluded_apps.iter().any(String::is_empty));
    }

    #[test]
    fn missing_file_gives_defaults() {
        let config = Config::load(Path::new("/nonexistent/supereditr.json"));
        assert_eq!(config.default_preset().id, "proofread");
        assert_eq!(config.auto_popup, AUTO_POPUP);
    }

    #[test]
    fn a_saved_choice_of_automatic_suggestions_is_kept_on_every_system() {
        let on: Config = serde_json::from_str(r#"{"auto_popup": true}"#).unwrap();
        assert!(on.auto_popup);
        let off: Config = serde_json::from_str(r#"{"auto_popup": false}"#).unwrap();
        assert!(!off.auto_popup);
        let never_chosen: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(never_chosen.auto_popup, AUTO_POPUP);
    }

    #[test]
    fn settings_saved_before_sentence_selection_turn_it_on() {
        let old: Config = serde_json::from_str(r#"{"auto_popup": false}"#).unwrap();
        assert!(old.select_sentence);
        let off: Config = serde_json::from_str(r#"{"select_sentence": false}"#).unwrap();
        assert!(!off.select_sentence);
    }

    #[test]
    fn settings_saved_before_keep_formatting_turn_it_on() {
        let old: Config = serde_json::from_str(r#"{"auto_popup": false}"#).unwrap();
        assert!(old.keep_formatting);
    }
}
