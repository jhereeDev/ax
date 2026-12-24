# Validation and remaining work

TX (formerly AX) is an experimental preview, not a production assurance claim.

## TX 0.7.1 rename and packaging

- The TX installer was built from `fec0a37`; later release commits update documentation and repository metadata only.
- Frontend build and 206 browser tests passed; five workbench tests passed again after the icon change. Linux Rust passed serially: 231 core and one integration, six ignores. A parallel run failed the unlinked-executable and crashed-window recovery tests; parallel instability remains unresolved.
- The musl helper and Windows production installer built successfully. Extracted helper and four notice files matched their inputs; the executable differed only by Tauri's expected three-byte bundle marker. Executable metadata and embedded icon identify TX.
- A separate debug Windows app with a disposable identity passed native title, welcome/status text, icon loading and clean exit. This is not a run of the shipped executable. Installation, upgrade/migration and real accounts remain untested for TX; Windows Rust tests were not rerun for the rename.

## AX 0.7.1 baseline

- Windows AI terminals no longer show AX's launch command. It is passed in an environment variable that is cleared before the program starts; the existing ConPTY test with awkward arguments covers the new path.
- Launch AIs pressed while a project is loading now waits instead of doing nothing, and a window opened for one project avoids storage that still holds another project's drafts.
- 206 browser tests; Linux Rust 231 core and one integration; Windows Rust 197 core and four desktop tests (four ignored). The native Windows and WSL checks described for 0.7.0 passed again.

## 0.7.0

- 204 browser tests passed with mocked native IPC, including software-rendered WebGL and recovery from a lost graphics context.
- Linux Rust: 231 core tests and one integration test passed, with six helper-test ignores. Windows Rust tests were first rerun for 0.7.1.
- An isolated Windows 11 debug build passed with real windows, ConPTY and WSL terminals and fake CLIs: two projects in two processes, closing and switching projects, a WSL project after a Windows one, review and revert with CRLF, launching two accounts, a selection arriving as one paste without Enter, an account locked against deletion by another window, and an unsaved draft recovered after a window was killed.
- On one machine with a 165 Hz display and an RTX 4060, one terminal printing 20,000 lines kept a 6.2 ms 95th-percentile frame time. This is a single measurement, not a benchmark against other terminals.

AI status is a reading of what each CLI shows. Codex's working title and both CLIs' question prompts were taken from the installed programs. Claude's working marker was not observed during a real task, so treat **Working** for Claude as unconfirmed. Send selection checks for a visible message box, but a CLI can open a prompt between that check and the paste.

Up to 16 windows can be open. Terminal checkpoints are shared between windows and capped, so the least recently updated leave first. Files that cannot be shown as text, including links, cannot be reverted from the review. Two windows can use one account at the same time; how each provider's CLI handles that is up to the CLI.

## 0.6 baseline

- 170 browser tests passed with mocked native IPC.
- Linux Rust: 222 core tests and one account-terminal integration passed (six helper-test ignores).
- Windows Rust: 187 core tests and four desktop tests passed (four helper-test ignores).
- Native Windows and WSL fixtures used actual terminal/helper processes and separate fake provider profiles. They covered malformed checkpoint archiving, authored handoffs, Claude→Codex and Codex→Claude reviews, source Stop and prepared paste without Enter.
- Linux MCP fixtures covered billing refusal, maximum handoff preservation, responsive ping/save during a review, cancellation and active-peer EOF cleanup.

## 0.6.1 patch

The checkpoint dialog previously had a body wider than its container. The patch sizes the dialog to the viewport, keeps footer controls visible while its body scrolls vertically, aligns checkboxes and opens the preview at the start. Recovery-only text now explains how it differs from an authored handoff.

- All 175 browser tests passed with mocked IPC, including 1920×1080, 1366×768, 900×640 and 595×930 checkpoint viewports, long account names, live peer labels and visible errors. The 29 affected language/terminal tests passed again after Windows import-path normalization; those browser tests ran on Linux, not Windows.
- Rust test builds for the x86-64 musl target passed 222 core tests and one integration test, with six helper-test ignores. An initial parallel run crashed with SIGBUS; a serial run and a fresh default-parallel rerun both passed. The initial crash remains unexplained.
- The actual release helper passed MCP handoff, cross-provider review, billing refusal, cancellation and EOF cleanup fixtures.
- An isolated Windows debug build with that helper passed actual Windows/WSL terminal fixtures using fake CLIs: malformed checkpoint preservation, authored handoff, both peer-provider directions, source Stop and prepared insertion without Enter. Native WebView checks at an emulated 900×640 viewport confirmed no horizontal overflow, complete footer buttons and preview starting at the top.
- A clean staged-source export built its frontend using the existing installed dependency directory. This was not a fresh network install.

The final installer was built separately in release mode. Package inspection is described in the GitHub release notes. Windows Rust tests were not rerun for 0.6.1; the 187 core and four desktop results above belong to the 0.6 baseline. Installer execution and upgrade behavior have not been tested.

## Not established

Real authenticated provider cooperation, same-provider peer routing, real quota exhaustion, actual CLI MCP permission screens, installed upgrades/migration and full IME behavior remain manual checks. Native Windows active-peer cancellation and hard-killed WSL peer behavior were not separately exercised. The latest cancelled-start and incomplete-cleanup paths were source-reviewed without dedicated fault injection.

Authored handoffs depend on agents calling their tools. Snapshots may lag output by about ten seconds, and authored session files are not automatically pruned. Recognized permission-bypass flags suppress peer lists, but detection is not a complete policy parser. Other terminals remain independently active. No comparative RAM/CPU claim is made.

A browser test proves UI behavior with mocked IPC; it is not a native app test. A fake CLI proves routing, flags and lifecycle plumbing; it is not a real provider subscription or model test.
