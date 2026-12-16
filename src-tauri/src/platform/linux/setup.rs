//! The Linux setup page, and Set up Omarchy with its uninstall.
//!
//! Set up Omarchy changes only files in the user's own config folder, and says which before it
//! does: it adds `--force-renderer-accessibility` to the Chromium, Electron and VS Code flag files,
//! so they expose text, and turns on opening at login. Each flag line it adds follows a comment that
//! marks it as SuperEditr's, which is how `supereditr uninstall-omarchy` finds exactly what to take
//! out. Omarchy's own files (`/usr/share/omarchy`) and the Hyprland config (`~/.config/hypr/`) are
//! never touched: SuperEditr's binds and window rule exist only at runtime.

use super::desktop::SetupCheck;
use crate::secrets::{CredentialStore, Secrets, can_store_key};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use supereditr_core::provider::ProviderKind;

/// Makes Chromium and Electron expose web page text to accessibility.
pub const FLAG: &str = "--force-renderer-accessibility";
/// The flag files Set up Omarchy adds the flag to, in the config folder. Arch's `chromium` launcher,
/// `electron*` wrappers and `visual-studio-code-bin` launcher read them, and all skip `#` comments.
pub const FLAG_FILES: &[&str] = &["chromium-flags.conf", "electron-flags.conf", VS_CODE_FLAGS];
/// VS Code's launcher reads this file and not the Electron one.
const VS_CODE_FLAGS: &str = "code-flags.conf";
/// The autostart entry, in the config folder. The autostart plugin writes it.
pub const AUTOSTART: &str = "autostart/supereditr.desktop";

/// Every comment SuperEditr writes starts so; the flag line follows it.
const MARK: &str = "# SuperEditr added the next line so it can read web pages and Electron apps.";
const REMOVE_HINT: &str = " `supereditr uninstall-omarchy` removes both.";
/// Added to the comment when SuperEditr created the file, so the uninstall removes it.
const CREATED: &str = " It created this file.";
/// Added when the file didn't end in a line break, so the uninstall takes that out too.
const JOINED: &str = " It also added the line break before this comment.";

/// The user's config folder: `$XDG_CONFIG_HOME`, or `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// A path for display: `~/.config/…` in place of the home folder.
pub fn tilde(path: &Path) -> String {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) if path.starts_with(&home) => {
            format!("~/{}", path.strip_prefix(&home).unwrap_or(path).display())
        }
        _ => path.display().to_string(),
    }
}

/// Whether a flag file's lines already pass the flag, from SuperEditr or not.
fn has_flag(text: &str) -> bool {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .any(|line| line.split_whitespace().any(|w| w == FLAG))
}

/// Whether the flag file `name` in the config folder passes the flag.
pub fn file_has_flag(config: &Path, name: &str) -> bool {
    std::fs::read_to_string(config.join(name)).is_ok_and(|text| has_flag(&text))
}

/// The flag file an app's launcher reads, for the apps SuperEditr is sure of: Chromium, and VS
/// Code through `visual-studio-code-bin`. Other Electron apps can read a per-version file.
pub fn flag_file(app_id: &str) -> Option<&'static str> {
    match app_id.to_ascii_lowercase().as_str() {
        "chromium" => Some("chromium-flags.conf"),
        "code" | "code-url-handler" | "com.microsoft.vscode" => Some(VS_CODE_FLAGS),
        _ => None,
    }
}

/// The text of a flag file with SuperEditr's lines added, or `None` when the flag is already there.
/// `existing` is `None` for a missing file.
fn with_flag(existing: Option<&str>) -> Option<String> {
    match existing {
        Some(text) if has_flag(text) => None,
        None => Some(format!("{MARK}{REMOVE_HINT}{CREATED}\n{FLAG}\n")),
        Some(text) if !text.is_empty() && !text.ends_with('\n') => {
            Some(format!("{text}\n{MARK}{REMOVE_HINT}{JOINED}\n{FLAG}\n"))
        }
        Some(text) => Some(format!("{text}{MARK}{REMOVE_HINT}\n{FLAG}\n")),
    }
}

/// What taking SuperEditr's lines out of a flag file leaves.
#[derive(Debug, PartialEq, Eq)]
enum Without {
    /// No SuperEditr lines: leave the file alone.
    Unchanged,
    /// Write this back.
    Text(String),
    /// SuperEditr created the file and nothing else is in it: delete it.
    Delete,
}

fn without_flag(text: &str) -> Without {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut kept = String::with_capacity(text.len());
    let mut created = false;
    let mut found = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let next_is_flag = lines.get(i + 1).is_some_and(|next| next.trim_end_matches(['\n', '\r']) == FLAG);
        if line.starts_with(MARK) && next_is_flag {
            found = true;
            created |= line.contains(CREATED.trim());
            // A line added after SuperEditr's still needs the break before it.
            let last = i + 2 == lines.len();
            if last && line.contains(JOINED.trim()) && kept.ends_with('\n') {
                kept.pop();
            }
            i += 2;
            continue;
        }
        kept.push_str(line);
        i += 1;
    }
    match (found, created) {
        (false, _) => Without::Unchanged,
        (true, true) if kept.trim().is_empty() => Without::Delete,
        (true, _) => Without::Text(kept),
    }
}

/// One change Set up Omarchy makes, as the page lists it before making it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// The file, as `~/.config/…`.
    pub path: String,
    pub what: String,
    /// False when it's already in place.
    pub needed: bool,
}

/// What the flag does in the program that reads this flag file.
fn flag_effect(name: &str) -> &'static str {
    match name {
        VS_CODE_FLAGS => "VS Code exposes its editor text",
        name if name.starts_with("chromium") => "Chromium exposes web page text",
        _ => "Electron apps expose web page text",
    }
}

/// The flag-file changes, for the files under `config`.
pub fn flag_changes(config: &Path) -> Vec<Change> {
    FLAG_FILES
        .iter()
        .map(|name| {
            let path = config.join(name);
            let existing = std::fs::read_to_string(&path).ok();
            let effect = flag_effect(name);
            let needed = with_flag(existing.as_deref()).is_some();
            let mut what = match (&existing, needed) {
                (_, false) => format!("{FLAG} is already set, so {effect}."),
                (None, true) => format!("Create it with {FLAG}, so {effect}."),
                (Some(_), true) => format!("Add {FLAG}, with a comment marking it as SuperEditr’s, so {effect}."),
            };
            if needed && *name == VS_CODE_FLAGS {
                what.push_str(" VS Code then shows “Screen Reader Optimized” in its status bar.");
            }
            Change { needed, path: tilde(&path), what }
        })
        .collect()
}

/// Adds the flag to each flag file under `config` that lacks it. Returns what it did.
pub fn add_flags(config: &Path) -> std::io::Result<Vec<String>> {
    let mut done = Vec::new();
    for name in FLAG_FILES {
        let path = config.join(name);
        let existing = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(text) = with_flag(existing.as_deref()) {
            std::fs::create_dir_all(config)?;
            write_whole(&path, &text)?;
            done.push(format!("Added {FLAG} to {}", tilde(&path)));
        }
    }
    Ok(done)
}

/// Takes SuperEditr's lines out of the flag files under `config`, and deletes a file SuperEditr
/// created once nothing else is in it. Returns what it did.
pub fn remove_flags(config: &Path) -> std::io::Result<Vec<String>> {
    let mut done = Vec::new();
    for name in FLAG_FILES {
        let path = config.join(name);
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        match without_flag(&text) {
            Without::Unchanged => continue,
            Without::Text(text) => {
                write_whole(&path, &text)?;
                done.push(format!("Removed SuperEditr’s {FLAG} lines from {}", tilde(&path)));
            }
            // A link is the user's, whoever made the file: it stays, and so does the file, empty.
            Without::Delete if path.is_symlink() => {
                write_whole(&path, "")?;
                done.push(format!("Removed SuperEditr’s {FLAG} lines from {}", tilde(&path)));
            }
            Without::Delete => {
                std::fs::remove_file(&path)?;
                done.push(format!("Deleted {}, which SuperEditr created", tilde(&path)));
            }
        }
        if *name == VS_CODE_FLAGS {
            done.push(
                "VS Code remembers its screen reader mode. To turn it off, set \"editor.accessibilitySupport\": \"off\" in VS Code’s settings.".into(),
            );
        }
    }
    Ok(done)
}

/// Writes a file in one step, keeping its permissions, so a crash can't leave half of it. A link,
/// such as one a dotfile manager made, stays a link: the file it points to is the one written,
/// or created when the link points to nothing.
fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    let path = &link_target(path)?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let tmp = path.with_extension("conf.supereditr-tmp");
    std::fs::write(&tmp, text)?;
    if let Ok(meta) = std::fs::metadata(path) {
        std::fs::set_permissions(&tmp, meta.permissions())?;
    }
    std::fs::rename(tmp, path)
}

/// The path `path` leads to through any links, whether or not a file is there.
fn link_target(path: &Path) -> std::io::Result<PathBuf> {
    /// As many links as Linux itself follows.
    const MOST_LINKS: usize = 40;
    let mut path = path.to_path_buf();
    for _ in 0..MOST_LINKS {
        if !path.is_symlink() {
            return Ok(path);
        }
        // A relative link counts from its own folder; joining an absolute one replaces the path.
        let target = std::fs::read_link(&path)?;
        path = path.parent().unwrap_or(Path::new("")).join(target);
    }
    Err(std::io::Error::other(format!("{} is a link that leads back to itself", tilde(&path))))
}

/// Removes the autostart entry. Returns what it did.
pub fn remove_autostart(config: &Path) -> std::io::Result<Option<String>> {
    let path = config.join(AUTOSTART);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(Some(format!("Deleted {}, so SuperEditr no longer opens at login", tilde(&path)))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Asks systemd to read the autostart entries again. Its user manager turns them into units only
/// when it starts or reloads, and it can outlive a login (an open SSH session, lingering), so an
/// entry added or removed meanwhile would otherwise be missed at the next login. A reload runs
/// every generator again, which on a busy machine can take seconds, so SuperEditr waits for at most
/// [`RELOAD_LIMIT`]; the manager finishes the reload either way.
pub fn reload_autostart() {
    let mut reload = std::process::Command::new("systemctl");
    reload.args(["--user", "daemon-reload"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    if run_for_at_most(reload, RELOAD_LIMIT).is_none() {
        super::trace(format_args!("systemd: stopped waiting for its reload after {RELOAD_LIMIT:?}"));
    }
}

const RELOAD_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs `command` and waits for it for at most `limit`, then stops it. Returns how it exited, or
/// `None` when it didn't start or was stopped.
fn run_for_at_most(mut command: std::process::Command, limit: std::time::Duration) -> Option<std::process::ExitStatus> {
    let mut child = command.spawn().ok()?;
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().ok()? {
            return Some(status);
        }
        if started.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Whether the autostart entry is there and starts a SuperEditr that exists.
pub fn autostart_check(config: &Path) -> SetupCheck {
    let path = config.join(AUTOSTART);
    let exec = std::fs::read_to_string(&path).ok().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("Exec="))
            .map(|exec| exec.split_whitespace().next().unwrap_or("").to_string())
    });
    let (ok, detail) = match exec {
        None => (false, "Off. Set up Omarchy turns it on.".to_string()),
        Some(exec) if Path::new(&exec).is_file() => (true, format!("On ({})", tilde(&path))),
        Some(exec) => (false, format!("{} starts {exec}, which doesn’t exist", tilde(&path))),
    };
    SetupCheck { name: "Open at login".into(), ok, detail }
}

/// Whether Set up Omarchy's changes are all in place: the flag lines and opening at login. Settings
/// then stops opening on its own at launch, which would otherwise be at every login.
pub fn complete(config: &Path) -> bool {
    flags_check(config).ok && autostart_check(config).ok
}

/// The flag files' line on the setup page. Also flags per-version Electron files
/// (`electron43-flags.conf`), which Arch's wrapper reads in place of `electron-flags.conf`.
pub fn flags_check(config: &Path) -> SetupCheck {
    let missing: Vec<String> =
        FLAG_FILES.iter().filter(|name| !file_has_flag(config, name)).map(|name| tilde(&config.join(name))).collect();
    let overrides: Vec<String> = std::fs::read_dir(config)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with("electron")
                && name.ends_with("-flags.conf")
                && name != "electron-flags.conf"
                && !std::fs::read_to_string(config.join(name)).is_ok_and(|text| has_flag(&text))
        })
        .collect();
    let mut detail = if missing.is_empty() {
        format!("{FLAG} is set for Chromium, Electron apps and VS Code")
    } else {
        format!("{FLAG} isn’t in {}. Set up Omarchy adds it.", missing.join(" or "))
    };
    if !overrides.is_empty() {
        detail.push_str(&format!(
            " Electron apps that use {} read that file instead: add {FLAG} there yourself.",
            overrides.join(", ")
        ));
    }
    SetupCheck { name: "Web pages and Electron apps".into(), ok: missing.is_empty() && overrides.is_empty(), detail }
}

/// Whether a keyring in `data` (`~/.local/share`) is stored without a password. GNOME Keyring
/// writes an unlocked keyring as plain text starting `[keyring]`, and a locked one in a binary
/// format. Omarchy's default keyring has no password.
pub fn plain_keyrings(data: &Path) -> Vec<String> {
    std::fs::read_dir(data.join("keyrings"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "keyring"))
        .filter(|entry| {
            let mut head = [0u8; 9];
            std::fs::File::open(entry.path())
                .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head))
                .is_ok_and(|()| &head == b"[keyring]")
        })
        .map(|entry| entry.path().file_stem().unwrap_or_default().to_string_lossy().into_owned())
        .collect()
}

/// A Chromium or Electron program: they keep `resources.pak` next to the executable.
pub fn chromium_based(pid: i32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("resources.pak").is_file()))
        .unwrap_or(false)
}

/// Whether a process was started with the flag.
pub fn started_with_flag(pid: i32) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| has_flag_arg(&cmdline))
}

/// Whether a `/proc/<pid>/cmdline` passes the flag. Chromium rewrites its own as one string with
/// spaces between the arguments, in place of the usual NUL bytes.
fn has_flag_arg(cmdline: &[u8]) -> bool {
    cmdline.split(|b| *b == 0 || b.is_ascii_whitespace()).any(|arg| arg == FLAG.as_bytes())
}

/// `supereditr uninstall-omarchy [--purge]`: takes out what Set up Omarchy added. With `--purge`,
/// also deletes SuperEditr's settings, log and saved API keys. Returns the exit code.
pub fn uninstall_command(args: &[String]) -> i32 {
    let purge = args.iter().any(|arg| arg == "--purge");
    if let Some(unknown) = args.iter().find(|arg| *arg != "--purge") {
        eprintln!(
            "supereditr uninstall-omarchy: unknown option {unknown}. Usage: supereditr uninstall-omarchy [--purge]"
        );
        return 2;
    }
    let Some(config) = config_home() else {
        eprintln!("supereditr uninstall-omarchy: HOME isn’t set");
        return 1;
    };
    let mut failed = false;
    let mut report = |result: std::io::Result<Vec<String>>| match result {
        Ok(done) => done.iter().for_each(|line| println!("{line}")),
        Err(e) => {
            eprintln!("supereditr uninstall-omarchy: {e}");
            failed = true;
        }
    };
    report(remove_flags(&config));
    report(remove_autostart(&config).map(|done| done.into_iter().collect()));
    reload_autostart();
    if purge {
        let (done, errors) = purge_data(&config, &CredentialStore, super::log_path().as_deref());
        done.iter().for_each(|line| println!("{line}"));
        errors.iter().for_each(|error| eprintln!("supereditr uninstall-omarchy: {error}"));
        failed |= !errors.is_empty();
    } else {
        println!(
            "Kept SuperEditr’s settings and saved API keys. `supereditr uninstall-omarchy --purge` deletes them too."
        );
    }
    i32::from(failed)
}

/// Deletes SuperEditr's settings folders, its log and the API keys its settings name.
fn purge_data(config: &Path, secrets: &dyn Secrets, log: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let mut done = Vec::new();
    let mut errors = Vec::new();
    for id in [crate::IDENTIFIER, crate::OLD_IDENTIFIER] {
        let dir = config.join(id);
        if let Err(error) = purge_settings(&dir, secrets, &mut done) {
            errors.push(error);
        }
    }
    if let Some(log) = log {
        purge_logs(log, &mut done, &mut errors);
    }
    (done, errors)
}

#[derive(Deserialize)]
struct PurgeProfile {
    kind: ProviderKind,
    id: String,
}

fn purge_settings(dir: &Path, secrets: &dyn Secrets, done: &mut Vec<String>) -> Result<(), String> {
    let providers = purge_profiles(&dir.join("settings.json"))
        .map_err(|error| format!("Kept {}. Couldn’t read the saved provider IDs: {error}", tilde(dir)))?;
    let mut errors = Vec::new();
    for profile in providers.into_iter().filter(|profile| can_store_key(profile.kind)) {
        match secrets.delete(profile.kind, &profile.id) {
            Ok(0) => done.push(format!("No saved API key entries for {}", profile.id)),
            Ok(count) => done.push(format!("Deleted {count} saved API key entries for {}", profile.id)),
            Err(error) => errors.push(error),
        }
    }
    if !errors.is_empty() {
        return Err(format!("Kept {} so key cleanup can be retried. {}", tilde(dir), errors.join(" ")));
    }
    remove_purge_dir(dir, done)
}

fn purge_profiles(settings: &Path) -> Result<Vec<PurgeProfile>, String> {
    let bytes = match std::fs::read(settings) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let serde_json::Value::Object(mut object) = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?
    else {
        return Err("Expected a settings object.".into());
    };
    match object.remove("providers") {
        Some(providers) => serde_json::from_value(providers).map_err(|error| error.to_string()),
        None => Ok(Vec::new()),
    }
}

fn remove_purge_dir(dir: &Path, done: &mut Vec<String>) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => done.push(format!("Deleted {}", tilde(dir))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(format!("Couldn’t remove {}: {error}", tilde(dir))),
    }
    Ok(())
}

fn purge_logs(log: &Path, done: &mut Vec<String>, errors: &mut Vec<String>) {
    for log in [log.to_path_buf(), log.with_file_name("capture.old.log")] {
        match std::fs::remove_file(&log) {
            Ok(()) => done.push(format!("Deleted {}", tilde(&log))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => errors.push(format!("Couldn’t remove {}: {error}", tilde(&log))),
        }
    }
    if let Some(dir) = log.parent()
        && let Err(error) = std::fs::remove_dir(dir)
        && !matches!(error.kind(), std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::NotFound)
    {
        errors.push(format!("Couldn’t remove {}: {error}", tilde(dir)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OMARCHY: &str = "--ozone-platform=wayland\n--ozone-platform-hint=wayland\n--password-store=gnome-libsecret\n";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("supereditr-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_command_that_outlasts_its_limit_is_stopped() {
        let started = std::time::Instant::now();
        let mut slow = std::process::Command::new("sleep");
        slow.arg("10");
        assert_eq!(run_for_at_most(slow, std::time::Duration::from_millis(100)), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "waited {:?}", started.elapsed());
        let quick = run_for_at_most(std::process::Command::new("true"), std::time::Duration::from_secs(5));
        assert!(quick.is_some_and(|status| status.success()));
        assert_eq!(run_for_at_most(std::process::Command::new("/nonexistent/systemctl"), RELOAD_LIMIT), None);
    }

    #[test]
    fn only_chromium_and_vs_code_have_a_known_flag_file() {
        assert_eq!(flag_file("chromium"), Some("chromium-flags.conf"));
        assert_eq!(flag_file("code"), Some("code-flags.conf"));
        assert_eq!(flag_file("com.microsoft.VSCode"), Some("code-flags.conf"));
        assert_eq!(flag_file("Slack"), None, "an Electron app can read a per-version file");
    }

    #[test]
    fn the_flag_goes_after_a_comment_and_comes_out_exactly() {
        let added = with_flag(Some(OMARCHY)).unwrap();
        assert!(added.starts_with(OMARCHY));
        assert!(added.ends_with(&format!("{FLAG}\n")));
        assert!(has_flag(&added));
        assert_eq!(without_flag(&added), Without::Text(OMARCHY.into()));
    }

    #[test]
    fn a_flag_already_there_is_left_alone() {
        let theirs = format!("{OMARCHY}{FLAG}\n");
        assert_eq!(with_flag(Some(&theirs)), None);
        assert_eq!(without_flag(&theirs), Without::Unchanged, "the user's own line stays");
        assert_eq!(with_flag(Some("--a --force-renderer-accessibility\n")), None);
        assert!(with_flag(Some("# --force-renderer-accessibility\n")).is_some(), "a comment doesn't count");
    }

    #[test]
    fn a_file_supereditr_created_is_deleted_when_only_its_lines_are_left() {
        let created = with_flag(None).unwrap();
        assert!(has_flag(&created));
        assert_eq!(without_flag(&created), Without::Delete);
        // The user added a line of their own since: the file stays, with it.
        assert_eq!(without_flag(&format!("{created}--enable-foo\n")), Without::Text("--enable-foo\n".into()));
    }

    #[test]
    fn a_file_without_a_final_line_break_gets_it_back_as_it_was() {
        let theirs = "--ozone-platform=wayland";
        let added = with_flag(Some(theirs)).unwrap();
        assert_eq!(without_flag(&added), Without::Text(theirs.into()));
        assert_eq!(with_flag(Some("")).map(|text| without_flag(&text)), Some(Without::Text(String::new())));
    }

    #[test]
    fn a_line_added_after_supereditrs_isnt_joined_to_the_one_before() {
        let added = with_flag(Some("--ozone-platform=wayland")).unwrap();
        assert_eq!(
            without_flag(&format!("{added}--enable-foo\n")),
            Without::Text("--ozone-platform=wayland\n--enable-foo\n".into())
        );
    }

    #[test]
    fn a_linked_flag_file_stays_a_link() {
        let config = folder("linked");
        let real = config.join("dotfiles-chromium.conf");
        let link = config.join("chromium-flags.conf");
        std::fs::write(&real, OMARCHY).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        add_flags(&config).unwrap();
        assert!(has_flag(&std::fs::read_to_string(&real).unwrap()));
        remove_flags(&config).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), OMARCHY);

        // The link points to nothing: the file is made where it points, and emptied, not unlinked.
        std::fs::remove_file(&real).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("dotfiles-chromium.conf", &link).unwrap();
        add_flags(&config).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(has_flag(&std::fs::read_to_string(&real).unwrap()));
        remove_flags(&config).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "");
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_marker_without_its_flag_isnt_taken_for_supereditrs() {
        let edited = format!("{OMARCHY}{MARK}{REMOVE_HINT}\n--something-else\n");
        assert_eq!(without_flag(&edited), Without::Unchanged);
    }

    #[test]
    fn setting_up_and_removing_leaves_the_folder_as_it_was() {
        let config = folder("roundtrip");
        std::fs::write(config.join("chromium-flags.conf"), OMARCHY).unwrap();
        let changes = flag_changes(&config);
        assert_eq!(changes.len(), 3);
        assert!(changes.iter().all(|change| change.needed));

        let done = add_flags(&config).unwrap();
        assert_eq!(done.len(), 3);
        assert!(flags_check(&config).ok);
        assert!(flag_changes(&config).iter().all(|change| !change.needed));
        assert!(add_flags(&config).unwrap().is_empty(), "a second run changes nothing");

        remove_flags(&config).unwrap();
        assert_eq!(std::fs::read_to_string(config.join("chromium-flags.conf")).unwrap(), OMARCHY);
        assert!(!config.join("electron-flags.conf").exists());
        assert!(!config.join(VS_CODE_FLAGS).exists());
        assert!(remove_flags(&config).unwrap().is_empty());
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn vs_codes_own_flag_file_is_set_up_and_its_lasting_mode_is_explained() {
        let config = folder("vs-code");
        let listed = flag_changes(&config);
        let change = listed.iter().find(|change| change.path.ends_with(VS_CODE_FLAGS)).unwrap();
        assert!(change.what.contains("Screen Reader Optimized"), "{}", change.what);

        add_flags(&config).unwrap();
        assert!(has_flag(&std::fs::read_to_string(config.join(VS_CODE_FLAGS)).unwrap()));
        std::fs::remove_file(config.join(VS_CODE_FLAGS)).unwrap();
        assert!(!flags_check(&config).ok, "the other two files aren't enough");

        add_flags(&config).unwrap();
        let done = remove_flags(&config).unwrap();
        assert!(done.iter().any(|line| line.contains("editor.accessibilitySupport")), "{done:?}");
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_vs_code_flag_the_user_added_stays_and_needs_no_explaining() {
        let config = folder("vs-code-theirs");
        std::fs::write(config.join(VS_CODE_FLAGS), format!("{FLAG}\n")).unwrap();
        let listed = flag_changes(&config);
        assert!(listed.iter().any(|change| change.path.ends_with(VS_CODE_FLAGS) && !change.needed));
        let done = remove_flags(&config).unwrap();
        assert!(done.is_empty(), "{done:?}");
        assert_eq!(std::fs::read_to_string(config.join(VS_CODE_FLAGS)).unwrap(), format!("{FLAG}\n"));
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_per_version_electron_file_is_flagged() {
        let config = folder("electron-version");
        add_flags(&config).unwrap();
        assert!(flags_check(&config).ok);
        std::fs::write(config.join("electron43-flags.conf"), "--ozone-platform=wayland\n").unwrap();
        let check = flags_check(&config);
        assert!(!check.ok);
        assert!(check.detail.contains("electron43-flags.conf"), "{}", check.detail);
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn the_autostart_entry_is_checked_and_removed() {
        let config = folder("autostart");
        assert!(!autostart_check(&config).ok);
        std::fs::create_dir_all(config.join("autostart")).unwrap();
        let entry = config.join(AUTOSTART);
        std::fs::write(&entry, "[Desktop Entry]\nType=Application\nExec=/bin/sh\n").unwrap();
        assert!(autostart_check(&config).ok);
        std::fs::write(&entry, "[Desktop Entry]\nExec=/nowhere/supereditr\n").unwrap();
        assert!(!autostart_check(&config).ok);
        assert!(remove_autostart(&config).unwrap().is_some());
        assert!(!entry.exists());
        assert!(remove_autostart(&config).unwrap().is_none());
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn setup_is_complete_with_both_the_flags_and_opening_at_login() {
        let config = folder("complete");
        assert!(!complete(&config));
        add_flags(&config).unwrap();
        assert!(!complete(&config), "the flags alone");
        std::fs::create_dir_all(config.join("autostart")).unwrap();
        std::fs::write(config.join(AUTOSTART), "[Desktop Entry]\nType=Application\nExec=/bin/sh\n").unwrap();
        assert!(complete(&config));
        remove_flags(&config).unwrap();
        assert!(!complete(&config), "opening at login alone");
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_keyring_without_a_password_is_found() {
        let data = folder("keyrings");
        std::fs::create_dir_all(data.join("keyrings")).unwrap();
        std::fs::write(data.join("keyrings/Default_keyring.keyring"), "[keyring]\ndisplay-name=Default keyring\n")
            .unwrap();
        std::fs::write(data.join("keyrings/login.keyring"), b"GnomeKeyring\n\r\0\n\x01\x00").unwrap();
        std::fs::write(data.join("keyrings/default"), "Default_keyring").unwrap();
        assert_eq!(plain_keyrings(&data), vec!["Default_keyring".to_string()]);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_flag_is_found_in_either_kind_of_command_line() {
        assert!(has_flag_arg(b"/usr/lib/electron43/electron\0--force-renderer-accessibility\0app.asar\0"));
        // Chromium's own, as /proc shows it once Chromium has rewritten it.
        assert!(has_flag_arg(b"/usr/lib/chromium/chromium --ozone-platform=wayland --force-renderer-accessibility\0"));
        assert!(!has_flag_arg(b"/usr/lib/chromium/chromium --ozone-platform=wayland\0"));
        assert!(!has_flag_arg(b"/usr/lib/chromium/chromium --force-renderer-accessibility-extra\0"));
    }

    #[test]
    fn the_uninstall_command_refuses_unknown_options() {
        assert_eq!(uninstall_command(&["--purg".into()]), 2);
    }

    #[test]
    fn a_partial_keyring_purge_keeps_settings_for_retry() {
        let config = folder("purge-retry");
        let dir = config.join(crate::IDENTIFIER);
        std::fs::create_dir(&dir).unwrap();
        let settings = dir.join("settings.json");
        let original = r#"{"providers":[{"kind":"anthropic","id":"anthropic"}]}"#;
        std::fs::write(&settings, original).unwrap();
        let store = crate::secrets::FakeSecrets::default();
        store.set(ProviderKind::Anthropic, "anthropic", "test-key").unwrap();
        store.set(ProviderKind::Anthropic, "unrelated", "test-key").unwrap();
        store.old.lock().unwrap().insert("anthropic".into(), "test-legacy-key".into());
        *store.refuse_delete.lock().unwrap() = Some("anthropic".into());

        let (done, errors) = purge_data(&config, &store, None);
        assert!(done.is_empty());
        assert!(errors[0].contains("Deleted 1 credential entries"));
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), original);
        assert_eq!(store.key(ProviderKind::Anthropic, "anthropic"), None);
        assert!(store.old.lock().unwrap().contains_key("anthropic"));

        *store.refuse_delete.lock().unwrap() = None;
        let (done, errors) = purge_data(&config, &store, None);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(done.iter().any(|line| line.contains("Deleted 1 saved API key entries for anthropic")));
        assert!(store.old.lock().unwrap().is_empty());
        assert!(store.key(ProviderKind::Anthropic, "unrelated").is_some());
        assert!(!dir.exists());
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_purge_preserves_the_settings_when_provider_ids_cannot_be_verified() {
        let config = folder("purge-unknown");
        let dir = config.join(crate::OLD_IDENTIFIER);
        std::fs::create_dir(&dir).unwrap();
        let settings = dir.join("settings.json");
        let store = crate::secrets::FakeSecrets::default();
        for contents in [
            "{",
            r#"{"providers":[{"kind":"future_provider","id":"future-id"}]}"#,
            r#"{"providers":[{"kind":"anthropic"}]}"#,
        ] {
            std::fs::write(&settings, contents).unwrap();
            let (done, errors) = purge_data(&config, &store, None);
            assert!(done.is_empty());
            assert!(errors[0].contains("Couldn’t read the saved provider IDs"));
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), contents);
        }
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn a_purge_of_keyless_providers_needs_no_credential_store() {
        let config = folder("purge-keyless");
        let dir = config.join(crate::IDENTIFIER);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"providers":[{"kind":"ollama","id":"ollama"},{"kind":"claude_cli","id":"claudecli"}]}"#,
        )
        .unwrap();
        let store = crate::secrets::FakeSecrets { unavailable: true, ..Default::default() };
        let (done, errors) = purge_data(&config, &store, None);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(done, [format!("Deleted {}", tilde(&dir))]);
        assert!(!dir.exists());
        std::fs::remove_dir_all(config).unwrap();
    }
}
