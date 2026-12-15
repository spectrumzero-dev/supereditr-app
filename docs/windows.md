# SuperEditr on Windows

The [README](../README.md) describes SuperEditr with the Mac's keys and settings. This page covers what is particular to Windows: its requirements, installing it, its shortcuts, suggestions when you select text, permissions, how it differs from macOS, building it from source and uninstalling it.

## Requirements

SuperEditr runs on Windows 11 on x64 PCs.

## Install

Windows builds are early access. To install one, download `SuperEditr_<version>_x64-setup.exe` from the newest release that has it on [Releases](https://github.com/spectrumzero-dev/supereditr-app/releases) and run it. It installs for your user only, in `%LOCALAPPDATA%\SuperEditr`, without an administrator prompt, and installs Microsoft Edge WebView2 first if it's missing.

The installer isn't code-signed, so SmartScreen may show "Windows protected your PC": choose More info, then Run anyway. Smart App Control, where it's turned on, blocks unsigned apps and has no exception for a single app, so SuperEditr won't install there; Windows Security › App & browser control › Smart App Control settings shows whether it's on.

## Shortcuts

- The review shortcut is Ctrl+Shift+F2, the same key on common keyboard layouts; quick fix starts unbound. Settings → Shortcuts records others by the key Windows reports, so they follow your keyboard layout. With suggestions on their own turned off, a review starts only from the shortcut.
- A shortcut can be a double press: Ctrl or Alt with a letter or digit, pressed twice quickly, such as Ctrl+E E. A single press still reaches your app, a moment late. Settings refuses a double press with the Windows key, which Windows keeps for itself, and one with Ctrl+Alt, which many keyboard layouts use as AltGr to type characters.
- While a suggestion shows, your app stays in front with the keyboard, and SuperEditr's keyboard hook hands the panel its keys: Alt+Enter (or Enter) replaces your text, Tab steps through changes, Ctrl+C copies the fix and Esc closes it. Keys the panel doesn't use reach your app as usual, and so do Windows' own shortcuts (anything with the Windows key, Alt+Tab and the other Alt shortcuts, Ctrl+Esc). Clicking into your app closes the panel. Typing an instruction (/) moves the keyboard to the panel until it closes.

## Suggestions when you select text

Settings → General → Suggest as soon as I select text, or the choice on Get Started, makes a suggestion appear on its own a moment after you select text you're editing, as on macOS and Linux. It starts off on Windows. The same rules apply as for any automatic suggestion: the minimum and maximum selection, excluded apps, password managers and password fields, and the protections for letters, addresses and secrets.

- SuperEditr hears about a selection from UI Automation's text-selection-changed events, which it asks for only while the setting is on. It counts only those from the app in front, never from its own windows, and none for a moment after it reads or writes text itself.
- A suggestion is read through UI Automation alone: it never copies, and never reads a password field. A field UI Automation can't read shows nothing, and so does a web page in a WebView2 window (such as the new Outlook), whose events come from a process of their own. The shortcut still reviews any selection.
- When a selection is finished: one you drag with the mouse or make with Shift is reviewed about 0.1 s after you let go of the button and Shift, as on macOS; with Shift still held, after 1.5 s with no change. One made with neither held, such as Ctrl+A or a page selecting a field's text, is reviewed once it has gone 0.3 s without changing. SuperEditr looks at the mouse button and Shift only while a selection is being made, so it needs no mouse hook for this.
- The suggestion leaves the keyboard with your app: Alt+Enter replaces your text and Esc closes it, and the review shortcut gives it the rest of the panel's keys. A key you type in your app, or a click anywhere but the panel, hides it.

## Permissions

Windows needs no permission for SuperEditr to read the text you select.

## How it differs from macOS

The shortcuts and permissions above differ from the Mac's too. Beyond them:

- SuperEditr reads text through UI Automation and writes a fix with a checked paste: just before pasting it checks that the same field and selection are still there, afterwards it checks the text changed as expected, and it puts your clipboard back. When it can't confirm a step, nothing is written, or the panel stays open with the fix to copy. Terminals are copy-only; so are remote-desktop and virtual-machine windows, whose paste goes to another computer, and LibreOffice. Password fields and apps running as administrator are refused. VS Code exposes its editor's text only with `editor.accessibilitySupport` set to `on`.
- In a web page or an Electron app (Chrome, Edge, Slack, Teams), the fix also goes on the clipboard as HTML, with the formatting UI Automation reports for the selection: headings, lists, quotes, links, bold, italics and code. The editor then keeps that formatting when it pastes the fix. SuperEditr uses the formatting only when the page's elements read as exactly the selected text. Chromium reads an empty paragraph as only its line break, shared with the text before it, and SuperEditr reads the elements the same way, keeping the empty paragraph in the HTML. In Chromium browsers, SuperEditr can spend up to two seconds of the three-second field read reaching and reading the selected elements. If the walk stops early, exceeds 600 elements or finds formatting that doesn't match the selection, SuperEditr leaves the original untouched, copies the fix to the clipboard and explains why. Fields outside the browser get plain text only.
- A proofread with a few changes (up to four writes) in formatted text in a web page is applied change by change, last first, as on Linux: each change's words are found with the page's own text search, selected, checked to be selected, and pasted over, so the text around them, and its formatting, is never rewritten. Edge's search lands past the words by a character or more for each block or list item before them, and its character steps don't count characters as its text does, so where the search misses, the selection is stepped to the words, measuring where it is from the page's text after each step, and checked to hold just those words. Each change is a separate paste, so it takes about a quarter of a second per change. Every change's words are found this way before the first is written; if the page doesn't let SuperEditr find or select them before anything is written, the whole selection is replaced as above. If a later change still can't be written, the panel says only part of the fix was applied. Unlike on Linux, the caret is left after the first change in the text rather than at the end of the selection.
- Double presses and the panel's keys come from a low-level keyboard hook, which plays the part of macOS's keyboard tap. It runs on its own thread and hands anything slow to another, since Windows removes a hook that's slow to answer, and it lets every key SuperEditr doesn't use straight through. It's off while an excluded app or a password field is in front. Windows removes a hook without saying so, so after input the hook didn't see SuperEditr sends itself a key that does nothing; when the hook misses it, SuperEditr installs the hook again and notes it in the diagnostic log. If the hook can't be installed, double presses don't work and the panel takes the keyboard for the review, giving it back to your app when it closes.
- Suggestions when you select text reach only the fields UI Automation can read, and pages in WebView2 windows get none (see above).
- API keys are saved in Windows Credential Manager, not in SuperEditr's settings.
- Opening at login is a value under your user's Run key, which Task Manager's Startup apps can also turn off.
- Release builds download an update when they find one and install it when you're not using SuperEditr (no review, panel or SuperEditr window open, and no typing for a minute), when you choose Restart to Update, or when you quit. The installer starts SuperEditr again afterwards.
- The diagnostic log is `%LOCALAPPDATA%\SuperEditr\Logs\capture.log`.

## Build from source

To build it from source, the requirements are Windows 11 on x64, Visual Studio 2022 Build Tools with "Desktop development with C++" (MSVC and the Windows 11 SDK), Rust (via `rustup`), Node.js 22+ and Git for Windows. In Git Bash:

```bash
./scripts/check.sh
./ui/node_modules/.bin/tauri build --bundles nsis
```

The installer is written to `target/release/bundle/nsis/`.

`scripts/ui-smoke-windows.sh` runs the live Windows UI tests on a disposable Windows test machine over SSH; see the script's header for its options.

## Uninstall

To remove SuperEditr, use Settings › Apps › Installed apps; tick "Delete the application data" to also delete its settings, its log and the API keys it saved.
