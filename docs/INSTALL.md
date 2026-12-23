# Windows preview installation

Download the installer and SHA256SUMS.txt from the matching GitHub release. The installer is unsigned; Windows may display a publisher warning. Confirm the release URL and checksum before deciding whether to run it. Native fixtures ran on Windows 11 with fake CLI accounts. The 0.7.0 checks used an isolated debug build; the release installer was packaged separately. Close every AX window before updating, and do not run 0.6 and 0.7 at the same time. Other Windows versions and installed upgrade/migration paths are unverified.

Save drafts, checkpoint important work and close AX before updating. Back up projects and app data first if you need to preserve recovery/history. Keep the previous installer available. There is no automatic update mechanism.

Install Claude Code or Codex separately, in the runtime where you will work. A Windows installation of a CLI is separate from its WSL installation. Provider authentication and subscriptions remain with their CLIs.

Open a small test project first. In **Agents → Add account**, use different IDs and `cli-isolated` profiles for separate accounts. Native Windows profiles can leave the configuration folder blank for AX to create an account-specific location. WSL profiles need separate absolute Linux paths outside the project. Click **Sign in** and authenticate with the intended account; AX does not copy existing logins.

See [Terminal workflow](TERMINALS.md) to test handoff and account switching. Do not rely on an untested account/permission flow for your only copy of important work.
