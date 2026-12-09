//! Checks tests/contracts/driver-constants.json: the values the end-to-end UI drivers copy from the
//! app, such as the panel's size and the double-press window.
//!
//! A driver can't import the app's Rust constants, so each keeps its own copy. These tests check
//! that each copy is still declared in its driver as the fixture says, that the app still declares
//! the value as the fixture says, and that both declare the fixture's value; and, where the tests
//! can reach the app's constant, that it holds that value. Changing a value in the app then fails
//! until the fixture and every driver that copies it change with it.

use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;
use supereditr_core::Config;

fn repository() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

fn read(file: &str) -> String {
    std::fs::read_to_string(repository().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn constants() -> Vec<Value> {
    let fixture: Value = serde_json::from_str(&read("tests/contracts/driver-constants.json")).unwrap();
    fixture["constants"].as_array().unwrap().clone()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key} missing in {value}"))
}

/// The last number in a declaration: decimal or hexadecimal, with `_` between digits allowed.
fn last_number(declaration: &str) -> f64 {
    let number = Regex::new(r"0x[0-9A-Fa-f_]+|[0-9][0-9_]*(\.[0-9]+)?").unwrap();
    let found = number.find_iter(declaration).last().unwrap_or_else(|| panic!("no number in {declaration:?}"));
    let digits = found.as_str().replace('_', "");
    match digits.strip_prefix("0x") {
        Some(hex) => i64::from_str_radix(hex, 16).unwrap() as f64,
        None => digits.parse().unwrap(),
    }
}

/// Whether a line of `source` starts with `declaration`, after its indentation, and doesn't go on
/// with more of the same word or number.
fn declares(source: &str, declaration: &str) -> bool {
    source.lines().any(|line| {
        line.trim_start()
            .strip_prefix(declaration)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.'))
    })
}

#[test]
fn a_declaration_is_its_whole_line_start() {
    assert!(declares("    pub const WIDTH: f64 = 548.0;\n", "pub const WIDTH: f64 = 548.0;"));
    assert!(declares("MAX_WRITES=4\n", "MAX_WRITES=4"));
    assert!(declares("const REPLAY_MARK: i64 = 0x5345_4454; // \"SEDT\"", "const REPLAY_MARK: i64 = 0x5345_4454;"));
    assert!(!declares("MAX_WRITES=40\n", "MAX_WRITES=4"));
    assert!(!declares("# MAX_WRITES=4\n", "MAX_WRITES=4"));
    assert!(!declares("let panelWidth: CGFloat = 548.5", "let panelWidth: CGFloat = 548"));
    assert_eq!(last_number("pub const WINDOW: Duration = Duration::from_millis(300);"), 300.0);
    assert_eq!(last_number("const REPLAY_MARK: i64 = 0x5345_4454;"), 1_397_048_404.0);
    assert_eq!(last_number("auto_max_chars: 2_000,"), 2000.0);
}

/// The app's own value for `id`, where these tests can reach it.
fn app_value(id: &str) -> Option<f64> {
    let ms = |d: Duration| d.as_millis() as f64;
    Some(match id {
        "panel-width" => crate::overlay::WIDTH,
        "panel-pad-side" => crate::overlay::PAD_SIDE,
        "panel-pad-top" => crate::overlay::PAD_TOP,
        "panel-pad-bottom" => crate::overlay::PAD_BOTTOM,
        "panel-gap" => crate::overlay::GAP,
        "double-press-window" => ms(crate::double_press::WINDOW),
        "hook-probe-every" => f64::from(crate::key_hook::PROBE_EVERY_MS),
        "auto-max-chars" => Config::default().auto_max_chars as f64,
        // Private to their modules, or built for one system only: the declaration is checked.
        "guide-card-width" | "guide-shadow" | "replay-mark" | "max-writes" => return None,
        other => panic!("tests/contracts/driver-constants.json lists {other}, which these tests don't know"),
    })
}

#[test]
fn each_value_is_the_apps() {
    let mut ids = BTreeSet::new();
    for constant in constants() {
        let id = text(&constant, "id");
        assert!(ids.insert(id.to_string()), "{id} is listed twice");
        let value = constant["value"].as_f64().unwrap();
        if let Some(app) = app_value(id) {
            assert_eq!(
                app, value,
                "{id}: the app's value changed; update tests/contracts/driver-constants.json and the drivers"
            );
        }
    }
}

#[test]
fn each_declaration_is_in_its_file_with_the_value() {
    for constant in constants() {
        let id = text(&constant, "id");
        let value = constant["value"].as_f64().unwrap();
        let app = constant["app"].as_array().unwrap();
        let drivers = constant["drivers"].as_array().unwrap();
        assert!(!app.is_empty(), "{id}: no app declaration");
        assert!(!drivers.is_empty(), "{id}: no driver copies it, so it needn't be listed");
        for (side, declaration) in app.iter().map(|d| ("app", d)).chain(drivers.iter().map(|d| ("driver", d))) {
            let (file, declared) = (text(declaration, "file"), text(declaration, "text"));
            if side == "driver" {
                assert!(file.starts_with("tests/ui/") || file.starts_with("scripts/ui-smoke"), "{file} isn't a driver");
            }
            assert!(
                declares(&read(file), declared),
                "{id}: {file} no longer declares {declared:?}; change the app, the fixture and every driver together"
            );
            assert_eq!(last_number(declared), value, "{id}: {file}'s {declared:?} isn't {value}");
        }
    }
}
