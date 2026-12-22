# Validation and remaining work

AX is an experimental preview, not a production assurance claim.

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
