# Contributing to SuperEditr

Bug reports, fixes and improvements are welcome. Open an issue first for anything large, so we can agree on the approach before you spend time on it.

## Build and check

Requirements and build steps are in the [README](README.md#build-from-source). Run every check before you open a pull request:

```bash
./scripts/check.sh
```

It runs formatting, Clippy with warnings as errors, the Rust tests, a check that the UI's generated IPC types match the Rust ones, and the UI type check, tests and build. CI runs the same script on macOS, Linux and Windows on every pull request, except one that changes only Markdown at the repository root or under `docs/`, which the script doesn't read. [Testing](docs/testing.md) describes the test layers and where a new test belongs: at the lowest layer that can catch the bug.

Code that captures or replaces text in other apps lives in `src-tauri/src/platform/`, with a module per system. Each has a pretend desktop (`testing.rs`) that its capture and replace decisions are tested against, but how real apps answer shows only in the apps themselves, so say in the pull request which apps you tried and on which macOS version, Windows version or Linux desktop.

### Third-party licences

After changing `Cargo.lock`, `ui/package-lock.json` or `rust-toolchain.toml`, run `npm --prefix ui ci` and `python3 -I scripts/third-party-notices.py`, then commit the generated notices. Settings → About shows them offline, with a link to each package's source, and `scripts/check.sh` checks they are current. Dependabot's pull requests change the lockfiles but not the notices: there CI's check jobs regenerate them for the run, so the build and tests show their own result, and CI's notices job fails until someone runs those two commands on the pull request's branch and pushes the regenerated file. To credit vendored code, add an object to `scripts/third-party-extra.json` with `name`, `version`, `licence` (the SPDX expression), `source` (a link to that release) and `files` (a list of licence or notice paths relative to the repository root).

A package shipping no licence file is shown with the standard text for its declared licence and a link to its source. The Rust standard library follows `rust-toolchain.toml`, and the WebView2 loader follows the shipped `webview2-com-sys` crate. `vite build` fails when its module graph includes a module from a package, or a version of one, missing from the notices; a package whose code is tree-shaken still counts. A package the Svelte runtime imports, or one whose helpers a build tool adds as virtual modules (as Vite and Rolldown do), goes in `BUNDLED_JS` in the generator. The check skips every virtual module, even one whose id contains a package's path, so a package that reaches the bundle only that way must be listed there by hand.

### Secret rules

The local secret check imports rules from [Gitleaks v8.30.1](https://github.com/gitleaks/gitleaks/releases/tag/v8.30.1). Imported patterns require a distinctive leading literal and token boundaries. The [generated file header](crates/core/src/sensitive/gitleaks.rs) gives the import and exclusion counts and lists the reasons for exclusions, including rules that rely on a vendor keyword in surrounding text. The hand-written rows in [sensitive.rs](crates/core/src/sensitive.rs) cover additional formats and keep precedence when both tables recognize a format. The password and labelled-key heuristics run after the named rules.

Run `./scripts/sync-gitleaks.py` with Python 3.11+ and the repository Rust toolchain to regenerate the rules and their MIT license. When updating the release, update the tag and verify both upstream checksums in the script. Review the generated rules and exclusion reasons, then run `./scripts/check.sh`. The app builds from the checked-in rules without fetching Gitleaks.

For a new hand-written format, add a caught case and a lookalike in `crates/core/src/sensitive/tests.rs`. Every imported rule also has a generated caught case. The tests fail when a rule has no case that it catches. Prefer a fixed prefix over a broad pattern. Assemble made-up values from pieces at runtime. The rules should stay quiet on ordinary writing such as commit hashes, UUIDs, and placeholders like `your-api-key`.

## How a pull request lands

CI checks every pull request. A maintainer reviews it, may ask for changes, and merges it here once it's ready. Keep your branch up to date with `main`, and keep each pull request to one change.

## Licence

SuperEditr is licensed under the [Apache License 2.0](LICENSE). As section 5 of the licence says, anything you submit is licensed under the same terms unless you state otherwise. There is no contributor agreement to sign.

## Free and paid builds

Everything in this repository is free when you build it yourself. Official signed builds from supereditr.app may put some features, including contributed ones, in a paid tier. Pull requests that change how official builds are licensed or priced won't be merged.

## Name and logo

The code and icon files are licensed under Apache-2.0, but the licence grants no rights to use the SuperEditr name or logo as a trademark. If you publish your own build, see [TRADEMARKS.md](TRADEMARKS.md).

## Security

Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md), not in a public issue.
