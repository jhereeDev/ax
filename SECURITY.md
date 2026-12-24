# Security notes

TX is an experimental local coding tool. Opening a terminal or enabling direct editing gives installed programs access under your OS account. A workspace is not a sandbox for arbitrary terminal commands.

Peer reviews use read-only adapters, but natural-language collaboration instructions and local consent files are not an adversarial security boundary. Keep one primary writer and inspect proposed changes. Unknown billing requires explicit consent; do not assume an account has no extra-usage charges.

Agent account credentials remain in provider CLI profiles or the native credential storage. Keep those directories outside projects. Do not commit app data, recovery records, API keys, CLI profiles, `.env` files or terminal transcripts. Check screenshots and handoffs before sharing them.

Local snapshots may include sensitive terminal content and may lag output by about ten seconds. Author-created session files currently have no automatic pruning. Review the terminal guide for their behavior.

For a security issue, avoid posting credentials, private projects or exploit details in a public issue. Use GitHub's private vulnerability-reporting feature if enabled for this repository. General reproducible bugs without sensitive data can be filed as normal issues.
