# Terminals, accounts and handoffs

Use **Maximize terminals** to hide the upper editor/workflow area while retaining your terminal panes. Restore with the same control.

## Launch, status and sending code

**Launch AIs** (F10) starts each chosen account that is not already open and arranges the panes. Without accounts it starts one Claude and one Codex terminal. Use the command palette to choose which accounts it opens.

Each pane shows **Working**, **Ready** or **Needs you**. AX reads this from the terminal title, progress signals and the prompts on screen, so a CLI update can make it wrong; the terminal itself is always the truth. F8 moves to the next AI that needs you.

Ctrl+L pastes the selected code, with its file and line numbers, into an AI terminal. AX does not press Enter. It inserts only when it can see the CLI's message box and no question; otherwise it copies the code to your clipboard. Look at the pane before you press Enter, because a CLI can open a prompt at any moment.

## Projects and windows

Each window holds one project and runs as its own process, with its own drafts and workflow history. Accounts, settings and handoff records are shared. Opening another project while terminals are running asks whether to use a new window or stop them first.

## Reviewing changes

F7 opens the changed files against the last commit. **Accept** stages the file in Git. **Revert** restores the last commit and first keeps the discarded version, and any different staged version, in `.lean-ide-trash` inside the project. Both refuse if the file or its staged version changed after you opened the review. Files that cannot be shown as text, including links, must be reverted with Git.

## Session tools

Each Claude/Codex terminal receives session-local AX tools. No global provider settings are installed. Start a new terminal after adding peer accounts or updating AX.

- `save_handoff`: save public task progress, constraints, completed work, actual test results and next steps.
- `list_peers`: list up to eight configured CLI accounts for the current runtime.
- `ask_peer_review`: request a read-only second opinion when the user asks for collaboration. The primary stays sole writer. Example: “Ask the other account to review these changes; you remain the only writer.”

Normal CLI permissions still apply. Verified subscription profiles can receive peer requests; unknown billing is refused unless you explicitly allow possible charges for that account in the checkpoint dialog. Read-only peer requests are serialized per account and limited to eight attempts per tool-server process. Other independently opened terminals continue running.

## Test account switching without exhausting a subscription

1. Add and sign into two separate accounts for the same runtime.
2. In account A, ask: “Remember marker AX-TEST-42. Next step: create hello.txt containing handoff worked. Do not create it yet. Save an AX handoff using save_handoff.”
3. Choose **Switch AI**. Confirm that the selected record has an authored handoff with the marker and next step. **Recovery only** means no authored summary is available.
4. Select account B and choose **Stop source & open selected AI**. The selected source must stop before its replacement opens.
5. Finish any login/trust/permission prompts. At the normal message prompt choose **Insert handoff**, review the text and press Enter yourself.
6. B should continue from the unfinished step. Repeat in reverse. Same-provider peer routing still needs manual validation.

AX never submits this handoff automatically. If source progress changes while you preview, review again. Your edited handoff text is preserved alongside a new checkpoint, so removed private information is not silently reintroduced into the outgoing text.

## Recovery

AX also saves visible-output snapshots roughly every ten seconds while output changes, bounded to 128 records and 8 MiB across all windows; the least recently updated leave first. These are recovery context, not semantic task summaries. Structured handoffs depend on the agent using its tool; no universal pre-quota signal is available.

Review private content before sharing a handoff. You can disable visible-output capture per terminal. Deleting a recovery record does not delete authored handoff/session files; automatic pruning of those files is not implemented. A damaged recovery file can be archived without parsing its bytes.

Cleanup failure blocks switching while the source tab remains open. Old/closed sessions require confirmation that their previous processes really stopped. Do not confirm while another writer is still active.

## Automatic fallback

Ordinary terminals use manual Switch AI. **Agents → Chat with fallback** and isolated workflows have ordered backups triggered by recognized quota/rate-limit responses. Typing “I hit my limit” does not trigger fallback. These managed flows are separate from terminal handoffs and have their own billing/approval controls.
