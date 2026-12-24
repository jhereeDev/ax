# TX

Formerly AX. This source uses the TX name; existing published AX releases remain available at the links below.

A Windows coding workspace built around real Claude Code and Codex terminals.
Edit files, work in Windows or WSL, and prepare a handoff when switching AI accounts.

**Experimental preview.** The Windows installer is unsigned. TX is not affiliated with OpenAI or Anthropic. Bring your own installed CLIs and accounts.

[Download the Windows preview](https://github.com/jhereeDev/ax/releases/tag/v0.6.1) · [Install](docs/INSTALL.md) · [Terminal workflow](docs/TERMINALS.md) · [Build from source](docs/DEVELOPMENT.md)

## What it does

- Native Windows app using Tauri/Rust, CodeMirror and xterm.js/ConPTY.
- Windows and WSL project access, editable tabs, guarded saves, Git diffs, search and document previews.
- One window per project. Open several at once, switch the current one, or close it.
- **Launch AIs** (F10) opens every AI account you choose in one grid. Each pane shows whether that AI is working, ready or needs your answer.
- Send selected code to an AI (Ctrl+L), then review its changes side by side and accept or revert each file.
- Command palette (Ctrl+Shift+P), recent projects (F9) and GPU-drawn terminals with split, grid and full-height views.
- Separate CLI account profiles and session-local tools for authored handoffs and read-only peer reviews.
- **Switch AI** previews saved context, stops the selected source and opens the next account. You confirm insertion and press Enter yourself.
- Optional managed chat and isolated multi-step workflows with ordered backup accounts and approval before Apply.

Nothing starts an AI agent automatically when the app opens; Launch AIs runs only when you press it. Terminal switching is manual. Automatic quota fallback belongs to managed chat/workflows, not ordinary interactive terminals.

## Quick start

1. Install the Windows preview from Releases. Read [the install notes](docs/INSTALL.md).
2. Open a small Windows or WSL project. Install your chosen CLI in that same runtime.
3. Add accounts in **Agents**, choose separate `cli-isolated` profiles and sign in through each CLI.
4. Open a terminal. Ask the agent to save a TX handoff after a useful milestone.
5. Use **Switch AI** when you want to continue with another account. Check the preview and finish any CLI trust/login prompts before inserting it.

## Current limits

A recovery snapshot is visible terminal output, not an authored task summary. Structured handoffs depend on the agent using its tool. There is no universal advance warning for subscription limits.

Cross-provider routing has been exercised with fake CLIs through native Windows/WSL processes. Real authenticated provider cooperation, same-provider peer routing, actual quota exhaustion, installed upgrades and the full IME matrix remain manual checks. Read-only peer tools do not make a hostile primary agent safe. See [validation and limitations](docs/VALIDATION.md) and [security notes](SECURITY.md).

## Development

Requires Node/npm, Rust and platform prerequisites. Core tests can run on Linux without the desktop GUI libraries. The desktop target is Windows x64; Linux supplies the WSL helper.

```sh
npm ci
cargo fetch --manifest-path src-tauri/Cargo.toml --locked
npm run build
npx playwright install chromium
npm run test:ui
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --locked
```

The desktop bundle also needs the Linux helper; follow [the complete build instructions](docs/DEVELOPMENT.md). Browser-only preview does not provide native file/terminal access.

## License

TX source is [MIT licensed](LICENSE). Dependencies retain their respective licenses; see [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) and the bundled [Rust](third_party/rust-COPYRIGHT-library.html) and [musl](third_party/musl-COPYRIGHT) notices.
