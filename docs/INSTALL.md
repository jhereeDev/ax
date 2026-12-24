# Windows preview installation

Download the installer and SHA256SUMS.txt from the matching GitHub release. The installer is unsigned; Windows may display a publisher warning. Confirm the release URL and checksum before deciding whether to run it. Native fixtures ran on Windows 11 with fake CLI accounts. The 0.7.1 checks used an isolated debug build; the release installer was packaged separately. Close every AX or TX window before updating, and do not run 0.6 and 0.7 at the same time. Other Windows versions and installed upgrade/migration paths are unverified.

Save drafts, checkpoint important work and close AX or TX before updating. Back up projects and app data first if you need to preserve recovery/history. Keep the previous installer available. There is no automatic update mechanism.

Install Claude Code or Codex separately, in the runtime where you will work. A Windows installation of a CLI is separate from its WSL installation. Provider authentication and subscriptions remain with their CLIs.

Open a small test project first. In **Agents → Add account**, use different IDs and `cli-isolated` profiles for separate accounts. Native Windows profiles can leave the configuration folder blank for TX to create an account-specific location. WSL profiles need separate absolute Linux paths outside the project. Click **Sign in** and authenticate with the intended account; TX does not copy existing logins.

See [Terminal workflow](TERMINALS.md) to test handoff and account switching. Do not rely on an untested account/permission flow for your only copy of important work.

## TX name change

TX is the new display name for AX. The application identifier, account storage, recovery paths and terminal tool identifiers remain unchanged. Existing published installers still carry the AX name.

The NSIS installer uses the product name for its install directory, uninstall entry and shortcuts. TX may install alongside AX instead of replacing it. They share app data: never run both together, and never select **Delete application data** when removing AX if you want to keep those settings for TX. Save work and back up app data before uninstalling AX. A local unsigned TX 0.7.1 installer was built from `fec0a37`; it is not a public release. Installed migration remains unverified. `TERM_PROGRAM` becomes `TX`; update personal shell rules that explicitly match `AX`.

For this local TX preview, use `TX_0.7.1_x64-setup.exe` and its matching checksum supplied together. Keep the default TX folder; do not install into the existing AX folder. The installer may not detect AX running elsewhere, so close all AX windows first. Deleting application data while uninstalling either app deletes shared data for both.
