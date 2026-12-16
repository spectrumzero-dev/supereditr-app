# Testing SuperEditr

SuperEditr's tests come in layers, from pure functions to the app driving real apps on a real desktop. The lower layers run in seconds on any machine; the top one needs a desktop of its own and is slow.

## Reading check timings

`./scripts/check.sh` writes one wall time per stage to stderr, for example `check ui-tests 4.312s`. A failure also reports elapsed seconds since the script started and the command’s exit status. A successful run ends with the total time. A skipped platform script can return almost immediately, so read its skip message too.

## Which job runs each check

With no arguments, `./scripts/check.sh` runs all checks available locally. Each required CI job passes its own scope so shared checks run once per workflow. No platform job has to wait for another.

| Job | Checks |
|---|---|
| All three platforms | Install UI dependencies, run Clippy and workspace Rust tests, compare generated types, and build the UI. Rust compiles different platform modules and the build checks the installed bundle’s package paths. |
| Linux (`--ci-linux`) | Check versions, formatting, scripts, dependency advisories, notice fixtures and the Omarchy widget. Run the UI type check, Node and simulated DOM tests, and simulated Windows rollback scenarios. |
| macOS (`--ci-macos`) | Type-check the Swift smoke driver. |
| Windows (`--ci-windows`) | Run PowerShell file-lock races alongside the UI build, then PowerShell wait and parsing tests. Missing PowerShell fails this job. |
| Notices | Compare the committed notices against all desktop targets. Dependabot platform jobs still regenerate their temporary copies before building. |

The UI tests select the platform in the fixture, and the rollback scenarios use a simulated SSH host. Neither needs a live desktop. The full local run still supports `OVERLAP_SMOKE_LOCK=1` to run those scenarios alongside Clippy and the file-lock tests alongside UI checks.

Compare a focused test with a second full run after the same edit and with dependencies installed. For CI, compare the time from the first job starting to the last finishing with the sum of individual job durations. The latter counts overlapping work and differs from billed minutes. Compare desktop smoke sections separately because they include real application and window waits.

## The rule

Put each check at the lowest layer that can catch the bug. Add a live UI (smoke) check only for something the user sees that no lower layer can prove: how real apps behave, operating-system permissions, windows and focus, and what a paste actually does.

A bug found by a smoke test usually gets its regression test one or two layers down, where it runs on every pull request.

## The layers

| Layer | What it proves | Where | Runs with |
|---|---|---|---|
| Engine and shared rules | Pure logic: diffing, guardrails, settings, secret rules, the rules every platform applies, providers' wire formats against a local mock server | `crates/core` (unit tests beside the code, `crates/core/tests/`) | `cargo test -p supereditr-core` |
| Platform chains | A platform's capture and replace decisions, against a pretend desktop with a fake clock | `testing.rs` and the `tests` modules in `src-tauri/src/platform/{macos,linux,windows}/` | `cargo test -p supereditr` on that system |
| Review controller and commands | What a review does on each event, against a fake panel, platform and engine; saving settings and keys | `src-tauri/src/review/tests_handlers.rs`, `tests_runs.rs`, `src-tauri/src/commands/tests.rs` | `cargo test -p supereditr` |
| UI | Svelte components and the UI's own logic | `ui/src/**/*.test.ts`, component tests named `*.svelte.test.ts` | `npm --prefix ui test` (vitest) |
| Contracts | That Rust and the UI, or the app and the live UI drivers, agree on names, types, strings and log lines | `tests/contracts/`, with a test on each side (see `AGENTS.md`) | `scripts/check.sh` |
| Live UI (smoke) | The built app, driving real apps on a real desktop | `tests/ui/smoke.swift`, `tests/ui/linux/`, `tests/ui/windows/` | `scripts/ui-smoke.sh`, `scripts/ui-smoke-linux.sh`, `scripts/ui-smoke-windows.sh` |

A local `scripts/check.sh` runs every available layer except live UI. The required CI jobs together cover those layers on every pull request that changes anything but documentation. For one that changes only Markdown at the repository root or under `docs/`, which no check reads, the jobs report success without running the script, and the Windows job still checks the tree out so that a file name Windows rejects fails there (`scripts/ci-scope.sh` decides, and `tests/ci_scope_test.sh` tests it). A platform's chain tests compile and run only on that platform, so a change to another system's code is first compiled and tested in CI. A rerun of `check.sh` with warm Rust build artifacts takes seconds to a minute or two, depending on the machine; cold caches, locally or in CI, can add several minutes.

The macOS app suite includes an installed-app lookup for Finder by name and bundle ID, with PNG icon conversion. It needs access to the Mac's Launch Services and application icons. If a sandbox blocks that access, run the check in a session with normal access to those services.

The live UI tests run in the maintainers' full builds and can also be run against an isolated test desktop. Each run needs a test desktop to itself, so runs queue one at a time, and a run takes far longer than `check.sh`. A pull request gets them once it's ready to land; its author doesn't need to run them.

## Examples

- **A shared rule, in `crates/core`.** Every password manager must be on the default excluded apps. `every_password_manager_is_excluded_by_default` in `crates/core/src/policy.rs` checks the two tables against each other in microseconds. No smoke check could cover every password manager on every system.
- **A timing decision, in a platform chain.** A browser still building its accessibility tree is waited for four seconds and then copied from. `a_tree_that_never_comes_is_waited_for_four_seconds_then_copied` in `src-tauri/src/platform/macos/capture.rs` runs it against the pretend Mac in `testing.rs`, whose clock moves only while SuperEditr waits, so the four seconds take none.
- **A failure while writing, in the controller.** `a_failed_write_still_says_so_over_a_review_that_began_meanwhile` in `src-tauri/src/review/tests_handlers.rs` sets the fake host's write to fail and opens a second review during that write (`while_writing`), then checks the calls made and that the failure's notice takes the panel. A race like this is hard to produce on a real desktop and easy to set up against the fake.
- **A row in Settings, in vitest.** `ui/src/settings/Privacy.svelte.test.ts` mounts the Privacy page with a mocked app and checks that a password manager's row has no Remove button.
- **What only a real desktop shows, in a smoke test.** `tests/ui/smoke.swift` checks that a single ⌘E still reaches the app once the double-press window passes, and that ⌘E E opens the review without either press reaching the app: that depends on macOS delivering real key events to a real app.

## What a Windows smoke run does before its tests

On a Proxmox host, a run first waits, for 45 minutes at most, while the host backs up any guest. A backup reads the host's storage steadily for half an hour or more, and runs during one failed browser and panel checks on time limits that pass otherwise.

A run from a snapshot sets the test machine's clock forward, which makes every update and maintenance job scheduled since the snapshot overdue at once. `admin.ps1 quiet` holds those off first: Windows and app updaters, maintenance, Defender's scheduled scans and signature updates (real-time protection stays on), OneDrive and its tasks, and the desktop user's notifications. The run then waits until the machine has settled (its CPUs under 20 % busy for 15 s, for three minutes at most) and prints the busiest processes while it waits, so a run that started on a busy machine says so.

A notification on screen takes the foreground when the window in front closes, and then no other window can take it back. The driver puts such a notification away when it finds one holding the foreground. When a case still can't bring its window to the front, it fails one check that names the window that has the foreground, and the next case runs.

A browser with a fresh profile builds its accessibility tree when a client first asks, and its first answers can take seconds. A browser busy with the page, as after a paste, can answer as slowly. Before each field's review the driver asks for the focused field until an answer takes under 250 ms, up to nine times, and notes the answers when it asked more than once.

## When Windows blocks SuperEditr

Windows' antivirus judges each unsigned build as a new file, so it can block one build and not the next. When it refuses to start SuperEditr, or removes its program file, the driver fails one check, `Windows lets SuperEditr run`, and runs no further cases. After every run, and when the installer can't be copied to the test machine, `admin.ps1 detections` reads Defender's event log, before the machine is rolled back, and the run prints and saves it as `antivirus.txt`: each detection's name, file and time, and the version of Defender's definitions. Defender can refuse a file and record nothing for minutes, so the step also scans the installer and the installed program, which names what it refuses, and looks up one that is gone in Defender's quarantine. The results are saved first, and the step ends after five minutes (`SMOKE_WIN_SCAN_LIMIT`, in seconds) with whatever it has. Report a wrong detection to Microsoft with that name. Don't exclude SuperEditr from the antivirus or turn protection off to get a run through, because the people who install the build have neither.

## Testing Windows smoke rollback and locking

Run `tests/ui/windows/smoke-lock-test.sh` on any platform to check when the Windows smoke script may roll back a machine. It runs the driver against fake SSH and file-copy commands. The fake host keeps the lock with each snapshot and replies to lock requests by owner token. A simulated clock advances on each sleep, including the one-minute waits between backup retries.

Run `tests/ui/windows/lock-test.sh` with PowerShell installed to exercise the actual lock file, stale takeover, ownership and two eight-process races. Only the controller’s polling clock is simulated. Both suites run through `scripts/check.sh`, which reports their times separately.

## How the Windows smoke tests wait

A check fails because SuperEditr did the wrong thing or stopped making progress, never because the test machine is slow. Every wait that decides a check goes through `Wait-Until` in `tests/ui/windows/waits.ps1`. It has a usual time, and goes on past it, for two minutes at most, while SuperEditr (or the app the wait is about) is running and hasn't crashed. Once a run is 25 minutes old its waits end at their usual times, so a build that fails everything still finishes.

A wait that succeeds past its usual time prints `NOTE slow:` with the seconds it took. One that gives up prints why, then whether the process was running, its windows, the window in front and the last lines of `capture.log`. A check that something doesn't happen prints `NOT RUN` (`SKIP` in `results.tsv`), and fails nothing, when the step it depends on already failed.

Use `Look-For`, which ends at its time and says nothing, where finding nothing is fine. A time limit of SuperEditr's own, such as how soon a review says an app isn't responding, stays a plain check of the time taken. `tests/ui/windows/waits-test.sh` tests the waits with a pretend clock and fails if the driver gets a timed loop of its own; `scripts/check.sh` runs it where PowerShell is installed, so CI does on Windows.

## Changing what a smoke test reads

The live UI drivers find their way by the words in SuperEditr's windows and by lines in `capture.log`. Both are pinned by contracts (`tests/contracts/ui-wording.json` and `log-lines.json`), so rewording either fails `check.sh` until the fixture and the driver change with it.

The drivers also copy a few of the app's values, such as the panel's size, the double-press window and the most writes a proofread is pasted in. `tests/contracts/driver-constants.json` lists each, where the app declares it and where each driver does, so changing one in the app fails `check.sh` until every driver that copies it changes with it.

A check that something does not happen (no suggestion shows, Settings stays closed, Esc leaves the panel open) can't pass just because nothing happened yet. Each first waits for SuperEditr's own sign that it saw the event and decided, usually its `capture.log` line saying why, and fails without it; a short wait after that still gives a late window or paste time to show. Where SuperEditr has nothing to decide, as when a browser reports no selection at all, the check waits as before and then asks SuperEditr for something it must answer, so a SuperEditr that wasn't running or logging fails. When SuperEditr logs nothing as it decides to do nothing, add a line to `src-tauri/src/platform/log_lines.rs` and `log-lines.json`.

`scripts/ui-smoke.sh` and the Linux and Windows scripts describe their requirements and options in their headers; [macOS](macos.md#build-from-source), [Linux](linux.md#build-from-source) and [Windows](windows.md#build-from-source) say what each needs.
