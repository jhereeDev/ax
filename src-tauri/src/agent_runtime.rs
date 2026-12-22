//! Runtime glue. Accounts are frozen per run; credentials are looked up only at execution.
use crate::{
    agent_accounts::{Account, Registry},
    agent_api, agent_cli,
    agent_engine::{
        ApplyFailure, Event, ExecutionFailure, Run, Runtime, StartSpec, Step, StepOutput,
        SubscriptionStatus,
    },
    agent_process,
    agent_workspace::{self, ApplyReport, Change, Omission, RecoveryReport, Snapshot},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

pub struct NativeRuntime {
    registry: Arc<Registry>,
    accounts: BTreeMap<String, Account>,
    generations: BTreeMap<String, u64>,
    directory: PathBuf,
    fingerprint: String,
}
fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Run cancelled.".into())
    } else {
        Ok(())
    }
}
struct ExecutionClock {
    done: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    expired: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl ExecutionClock {
    fn start(parent: Arc<AtomicBool>, seconds: u64) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let expired = Arc::new(AtomicBool::new(false));
        let (d, c, e) = (done.clone(), cancel.clone(), expired.clone());
        let thread = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while !d.load(Ordering::Acquire) {
                let timed_out = start.elapsed() >= std::time::Duration::from_secs(seconds);
                if timed_out || parent.load(Ordering::Acquire) {
                    e.store(timed_out, Ordering::Release);
                    c.store(true, Ordering::Release);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        });
        Self {
            done,
            cancel,
            expired,
            thread: Some(thread),
        }
    }
}
impl Drop for ExecutionClock {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn run_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Err("Invalid run ID.".into())
    } else {
        Ok(())
    }
}
fn outside(path: &Path, original: &Path, isolated: &Path) -> Result<(), String> {
    let path = fs::canonicalize(path)
        .map_err(|_| "Agent executable or configuration path is unavailable.")?;
    let original = fs::canonicalize(original).map_err(|_| "Original workspace is unavailable.")?;
    let isolated = fs::canonicalize(isolated).map_err(|_| "Isolated storage is unavailable.")?;
    if path.starts_with(&original) || path.starts_with(&isolated) {
        Err("Agent executable and configuration must be outside the original and isolated projects.".into())
    } else {
        Ok(())
    }
}
/// Strip project/relative PATH entries so a trusted launcher cannot load project executables.
pub fn trusted_path(value: &str, original: &Path, isolated: &Path) -> Result<String, String> {
    let original = fs::canonicalize(original).map_err(|_| "Original workspace is unavailable.")?;
    let isolated = fs::canonicalize(isolated).map_err(|_| "Isolated storage is unavailable.")?;
    let paths: Vec<_> = std::env::split_paths(value)
        .filter_map(|p| {
            if !p.is_absolute() {
                return None;
            }
            let p = fs::canonicalize(p).ok()?;
            (!p.starts_with(&original) && !p.starts_with(&isolated))
                .then_some(dunce::simplified(&p).to_path_buf())
        })
        .collect();
    std::env::join_paths(paths)
        .map_err(|_| "Cannot construct agent PATH.".to_string())?
        .into_string()
        .map_err(|_| "Agent PATH must be Unicode.".into())
}
fn prompt(run: &Run, step: &Step) -> String {
    // Keep the task and role instruction intact; budget prior results newest-first.
    // The persisted full public outputs remain available in the run for human inspection.
    const LIMIT: usize = 256 * 1024;
    let mut text = format!("Task:\n{}\n\nStep instructions:\n{}\n\nWork only in this isolated workspace. Never access the original project or account configuration. Return public findings and results only.\n", run.task, step.instructions);
    let review = if !step.write {
        "\nReview without modifying any file. End your public response with exactly AX_REVIEW_PASS if no blocking issue remains; otherwise end with AX_REVIEW_FAIL.\n"
    } else {
        ""
    };
    let mut remaining = LIMIT.saturating_sub(text.len() + review.len() + 128);
    let mut previous = Vec::new();
    let mut truncated = false;
    for output in run.outputs.iter().rev() {
        let header = format!("\nPrevious public result ({}):\n", output.step_id);
        if remaining <= header.len() + 64 {
            truncated = true;
            break;
        }
        let budget = remaining - header.len() - 64;
        let mut start = output.text.len().saturating_sub(budget);
        while !output.text.is_char_boundary(start) {
            start += 1;
        }
        let omission = if start > 0 {
            truncated = true;
            "[Earlier text truncated; most recent findings follow]\n"
        } else {
            ""
        };
        let entry = format!("{header}{omission}{}\n", &output.text[start..]);
        remaining = remaining.saturating_sub(entry.len());
        previous.push(entry);
    }
    if truncated {
        text.push_str("\n[Prior results truncated to fit the prompt budget; full outputs remain in run history.]\n");
    }
    for entry in previous.iter().rev() {
        text.push_str(entry);
    }
    text.push_str(review);
    text
}

fn snapshot(run: &Run) -> Result<&Snapshot, String> {
    run.snapshot
        .as_ref()
        .ok_or_else(|| "Run has no isolated workspace.".into())
}
fn baseline_digest(snapshot: &Snapshot) -> Result<String, String> {
    let bytes = serde_json::to_vec(&snapshot.baseline).map_err(|_| "Invalid snapshot baseline.")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn delete_owned_run(directory: &Path, id: &str) -> Result<(), String> {
    run_id(id)?;
    let root = fs::canonicalize(directory).map_err(|_| "Run storage unavailable.")?;
    let target = root.join(id);
    let _lock = agent_workspace::lock_run(&target)?;
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("Run directory unavailable.".into()),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || fs::canonicalize(&target).map_err(|_| "Run directory unavailable.")? != target
    {
        return Err("Run directory ownership changed; refusing deletion.".into());
    }
    fs::remove_dir_all(target).map_err(|_| "Could not delete private run files.".into())
}
impl NativeRuntime {
    pub fn new(
        registry: Arc<Registry>,
        directory: PathBuf,
        spec: &StartSpec,
    ) -> Result<Self, String> {
        Self::for_runtime(registry, directory, spec, "native")
    }
    fn for_runtime(
        registry: Arc<Registry>,
        directory: PathBuf,
        spec: &StartSpec,
        runtime: &str,
    ) -> Result<Self, String> {
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let directory = fs::canonicalize(directory).map_err(|e| e.to_string())?;
        let listed = registry.list()?;
        let mut accounts = BTreeMap::new();
        let mut generations = BTreeMap::new();
        for account_id in spec.workflow.steps.iter().flat_map(|step| {
            std::iter::once(&step.account_id).chain(step.fallback_account_ids.iter())
        }) {
            let view = listed
                .accounts
                .iter()
                .find(|v| &v.account.id == account_id)
                .ok_or("Selected account no longer exists.")?;
            if view.account.runtime != runtime {
                return Err("Selected account must match the project runtime.".into());
            }
            if view.account.auth_mode == "api-key" && !view.has_secret {
                return Err("Selected account has no API key. Add it before starting.".into());
            }
            if !matches!(view.account.provider.as_str(), "codex" | "claude")
                && spec.workflow.steps.iter().any(|step| {
                    (&step.account_id == account_id
                        || step.fallback_account_ids.contains(account_id))
                        && (step.max_turns > 32 || step.max_output_tokens > 32768)
                })
            {
                return Err(
                    "API roles allow up to 32 turns and 32768 output tokens, including backups."
                        .into(),
                );
            }
            accounts.insert(view.account.id.clone(), view.account.clone());
            generations.insert(view.account.id.clone(), view.credential_generation);
        }
        let encoded = serde_json::to_vec(&(&generations, &accounts)).map_err(|e| e.to_string())?;
        let fingerprint = format!("{:x}", Sha256::digest(encoded));
        Ok(Self {
            registry,
            accounts,
            generations,
            directory,
            fingerprint,
        })
    }
    /// Recovery does not need the deleted/rotated provider account or credentials.
    pub fn for_recovery(registry: Arc<Registry>, directory: PathBuf) -> Result<Self, String> {
        let directory = fs::canonicalize(directory).map_err(|_| "Run storage is unavailable.")?;
        Ok(Self {
            registry,
            directory,
            accounts: BTreeMap::new(),
            generations: BTreeMap::new(),
            fingerprint: String::new(),
        })
    }
    fn current(&self) -> Result<(), String> {
        let listed = self.registry.list()?;
        for (id, account) in &self.accounts {
            let current = listed
                .accounts
                .iter()
                .find(|v| &v.account.id == id)
                .ok_or("Selected account was removed.")?;
            if self.generations.get(id).copied() != Some(current.credential_generation)
                || (account.auth_mode == "api-key" && !current.has_secret)
                || serde_json::to_value(&current.account).ok() != serde_json::to_value(account).ok()
            {
                return Err("Selected account configuration changed.".into());
            }
        }
        Ok(())
    }
    fn checked_snapshot<'a>(&self, run: &'a Run) -> Result<&'a Snapshot, String> {
        run_id(&run.id)?;
        let s = snapshot(run)?;
        if s.directory != self.directory.join(&run.id) || s.isolated != s.directory.join("work") {
            return Err("Run snapshot location does not match its private directory.".into());
        }
        if fs::canonicalize(&run.workspace).map_err(|_| "Original project unavailable.")?
            != s.source
        {
            return Err("Run snapshot original project changed.".into());
        }
        Ok(s)
    }
}
fn bounded_public(text: &str) -> String {
    let mut end = text.len().min(4000);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if end < text.len() {
        format!("{}\n[truncated]", &text[..end])
    } else {
        text.into()
    }
}
fn recent_public(text: &str) -> String {
    let mut start = text.len().saturating_sub(4000);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if start > 0 {
        format!("[earlier text truncated]\n{}", &text[start..])
    } else {
        text.into()
    }
}
fn billing_from_status(
    provider: &str,
    result: &agent_process::ProcessResult,
) -> SubscriptionStatus {
    let unknown = || {
        SubscriptionStatus::RequiresApproval(
            "Subscription billing could not be verified. This account may incur API charges."
                .into(),
        )
    };
    if result.cancelled || result.exit_code != 0 {
        return unknown();
    }
    match provider {
        "claude" => {
            let Ok(status) = serde_json::from_str::<serde_json::Value>(&result.stdout) else {
                return unknown();
            };
            if status["loggedIn"] == true
                && status["authMethod"] == "claude.ai"
                && status["apiKeySource"] == "none"
                && status["apiProvider"] == "firstParty"
                && matches!(
                    status["subscriptionType"].as_str(),
                    Some("pro" | "max" | "team" | "enterprise" | "ultra")
                )
            {
                SubscriptionStatus::VerifiedSubscription
            } else {
                unknown()
            }
        }
        "codex" => {
            // Exact CLI status, not a substring which could appear beside an API-key notice.
            let stdout = result.stdout.trim();
            let stderr = result.stderr.trim();
            if (stdout == "Logged in using ChatGPT" && stderr.is_empty())
                || (stderr == "Logged in using ChatGPT" && stdout.is_empty())
            {
                SubscriptionStatus::VerifiedSubscription
            } else {
                unknown()
            }
        }
        _ => unknown(),
    }
}
fn subscription_request(
    account: &Account,
    source: &Path,
    isolated: &Path,
    directory: &Path,
) -> Result<agent_process::Request, String> {
    if let Some(config) = &account.config_dir {
        outside(Path::new(config), source, isolated)?;
    }
    // Run status outside the project copy so a project cannot supply configuration/hooks.
    let mut request = agent_cli::build_request(account, directory, "", false, 15)?;
    outside(&request.program, source, isolated)?;
    request.args = if account.provider == "claude" {
        [
            "--setting-sources",
            "user",
            "--strict-mcp-config",
            "auth",
            "status",
            "--json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    } else {
        vec!["login".into(), "status".into()]
    };
    for (name, value) in &mut request.env {
        if name.eq_ignore_ascii_case("PATH") {
            *value = trusted_path(value, source, isolated)?;
        }
    }
    Ok(request)
}
fn verify_subscription(
    account: &Account,
    s: &Snapshot,
    cancel: Arc<AtomicBool>,
) -> Result<SubscriptionStatus, String> {
    check_login(account, &s.source, &s.isolated, &s.directory, cancel)
}
fn check_login(
    account: &Account,
    source: &Path,
    isolated: &Path,
    directory: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<SubscriptionStatus, String> {
    cancelled(&cancel)?;
    if !matches!(account.auth_mode.as_str(), "cli-current" | "cli-isolated") {
        return Ok(SubscriptionStatus::RequiresApproval(
            "This fallback uses API credentials and may incur charges.".into(),
        ));
    }
    let request = match subscription_request(account, source, isolated, directory) {
        Ok(request) => request,
        Err(_) => {
            return Ok(SubscriptionStatus::RequiresApproval(
                "Could not safely verify this CLI subscription account.".into(),
            ))
        }
    };
    let result = agent_process::run(request, cancel.clone());
    cancelled(&cancel)?;
    // Status stdout/stderr can contain account identity. Never persist or display either.
    Ok(match result {
        Ok(result) => billing_from_status(&account.provider, &result),
        Err(_) => SubscriptionStatus::RequiresApproval(
            "Subscription verification timed out or failed. Billing is unverified.".into(),
        ),
    })
}
/// Shared execution implementation, also called inside the dedicated Linux helper.
pub fn execute_account(
    account: &Account,
    key: Option<&str>,
    run: &Run,
    step: &Step,
    cancel: Arc<AtomicBool>,
    emit: &(dyn Fn(Event) + Send + Sync),
) -> Result<StepOutput, String> {
    execute_account_checked(account, key, run, step, cancel, emit)
        .map_err(|failure| failure.message)
}
pub fn execute_account_checked(
    account: &Account,
    key: Option<&str>,
    run: &Run,
    step: &Step,
    cancel: Arc<AtomicBool>,
    emit: &(dyn Fn(Event) + Send + Sync),
) -> Result<StepOutput, ExecutionFailure> {
    cancelled(&cancel)?;
    if !(1..=86400).contains(&step.timeout_seconds) {
        return Err("Invalid step timeout.".into());
    }
    let clock = ExecutionClock::start(cancel.clone(), step.timeout_seconds);
    let cancel = clock.cancel.clone();
    let s = snapshot(run)?;
    let text = prompt(run, step);
    let (output, input_tokens, output_tokens, cost_usd) = if matches!(
        account.auth_mode.as_str(),
        "cli-current" | "cli-isolated"
    ) {
        if let Some(config) = &account.config_dir {
            outside(Path::new(config), &s.source, &s.isolated)?;
        }
        let mut request = agent_cli::build_request(
            account,
            &s.isolated,
            &text,
            step.write,
            step.timeout_seconds,
        )?;
        outside(&request.program, &s.source, &s.isolated)?;
        for (name, value) in &mut request.env {
            if name.eq_ignore_ascii_case("PATH") {
                *value = trusted_path(value, &s.source, &s.isolated)?;
            }
        }
        let result = collect_cli(account, request, cancel.clone(), |text| {
            emit(Event {
                kind: "partialOutput".into(),
                message: bounded_public(text),
            })
        })
        .map_err(|error| ExecutionFailure {
            message: error.message,
            kind: error.kind,
        })?;
        (
            result.output,
            result.input_tokens,
            result.output_tokens,
            result.cost_usd,
        )
    } else {
        let result = agent_api::run_detailed(
                account,
                key.ok_or("API credential unavailable.")?,
                &s.isolated,
                &text,
                step.write,
                step.max_turns,
                step.max_output_tokens,
                cancel.clone(),
            )
            .map_err(|failure| {
                emit(Event {
                    kind: "partialUsage".into(),
                    message: format!(
                        "Failed API step: {} input and {} output tokens recorded; usage may be incomplete or unavailable.",
                        failure.partial.input_tokens, failure.partial.output_tokens
                    ),
                });
                for event in failure.partial.tool_events {
                    emit(Event { kind: "tool".into(), message: bounded_public(&event) });
                }
                if !failure.partial.output.is_empty() {
                    emit(Event { kind: "partialOutput".into(), message: bounded_public(&failure.partial.output) });
                }
                ExecutionFailure { message: failure.message, kind: failure.kind }
            })?;
        for event in result.tool_events {
            emit(Event {
                kind: "tool".into(),
                message: event,
            });
        }
        (
            result.output,
            result.input_tokens,
            result.output_tokens,
            None,
        )
    };
    if clock.expired.load(Ordering::Acquire) {
        return Err("Step time limit reached.".into());
    }
    cancelled(&cancel)?;
    Ok(StepOutput {
        step_id: step.id.clone(),
        review_passed: if step.write {
            None
        } else {
            Some(
                output
                    .trim_end()
                    .lines()
                    .last()
                    .is_some_and(|line| line.trim() == "AX_REVIEW_PASS"),
            )
        },
        text: output,
        input_tokens,
        output_tokens,
        cost_usd,
    })
}
impl Runtime for NativeRuntime {
    fn preflight(&self, spec: &StartSpec) -> Result<String, String> {
        self.current()?;
        let original = fs::canonicalize(&spec.workspace).map_err(|_| "Project is unavailable.")?;
        if !original.is_dir() || self.directory.starts_with(&original) {
            return Err("Run storage must be outside the project.".into());
        }
        for account_id in spec.workflow.steps.iter().flat_map(|step| {
            std::iter::once(&step.account_id).chain(step.fallback_account_ids.iter())
        }) {
            let account = self
                .accounts
                .get(account_id)
                .ok_or("Workflow account was not selected for this runtime.")?;
            if let Some(config) = &account.config_dir {
                outside(Path::new(config), &original, &self.directory)?;
            }
            if matches!(account.auth_mode.as_str(), "cli-current" | "cli-isolated") {
                let program = agent_process::resolve_builtin(&account.provider, &original)?;
                outside(&program, &original, &self.directory)?;
            }
        }
        Ok(self.fingerprint.clone())
    }
    fn prepare(&self, run: &Run, cancel: Arc<AtomicBool>) -> Result<Snapshot, String> {
        self.current()?;
        cancelled(&cancel)?;
        run_id(&run.id)?;
        let s = agent_workspace::prepare(Path::new(&run.workspace), &self.directory.join(&run.id))?;
        cancelled(&cancel)?;
        Ok(s)
    }
    fn execute(
        &self,
        run: &Run,
        step: &Step,
        cancel: Arc<AtomicBool>,
        emit: &(dyn Fn(Event) + Send + Sync),
    ) -> Result<StepOutput, String> {
        self.execute_checked(run, step, cancel, emit)
            .map_err(|failure| failure.message)
    }
    fn execute_checked(
        &self,
        run: &Run,
        step: &Step,
        cancel: Arc<AtomicBool>,
        emit: &(dyn Fn(Event) + Send + Sync),
    ) -> Result<StepOutput, ExecutionFailure> {
        self.current()?;
        self.checked_snapshot(run)?;
        let account = self
            .accounts
            .get(&step.account_id)
            .ok_or("Step account is unavailable.")?;
        let key = match account.auth_mode.as_str() {
            "api-key" => self
                .registry
                .get_secret(&account.id)?
                .ok_or("API key is unavailable.")
                .map(Some)?,
            "env" => Some(
                std::env::var(
                    account
                        .env_key
                        .as_deref()
                        .ok_or("API environment name missing.")?,
                )
                .map_err(|_| "API environment credential is unavailable.")?,
            ),
            _ => None,
        };
        self.current()?;
        execute_account_checked(account, key.as_deref(), run, step, cancel, emit)
    }
    fn fallback_subscription(
        &self,
        run: &Run,
        account_id: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<SubscriptionStatus, String> {
        self.current()?;
        let account = self
            .accounts
            .get(account_id)
            .ok_or("Fallback account was not selected for this run.")?;
        let status = verify_subscription(account, self.checked_snapshot(run)?, cancel)?;
        self.current()?;
        Ok(status)
    }
    fn changes(&self, run: &Run) -> Result<Vec<Change>, String> {
        agent_workspace::changes(self.checked_snapshot(run)?)
    }
    fn hash(&self, run: &Run) -> Result<String, String> {
        agent_workspace::review_fingerprint(self.checked_snapshot(run)?)
    }
    fn apply(&self, run: &Run, expected_hash: &str) -> Result<ApplyReport, String> {
        agent_workspace::apply(self.checked_snapshot(run)?, expected_hash)
    }
    fn apply_checked(&self, run: &Run, expected_hash: &str) -> Result<ApplyReport, ApplyFailure> {
        let s = self.checked_snapshot(run).map_err(|message| ApplyFailure {
            message,
            phase: agent_workspace::ApplyPhase::Refused,
        })?;
        agent_workspace::apply_classified(s, expected_hash).map_err(|failure| ApplyFailure {
            message: failure.message,
            phase: failure.phase,
        })
    }
    fn recover(&self, run: &Run) -> Result<RecoveryReport, String> {
        agent_workspace::recover(self.checked_snapshot(run)?)
    }
    fn preflight_apply(&self, run: &Run, expected_hash: &str) -> Result<Vec<String>, String> {
        agent_workspace::preflight_apply(self.checked_snapshot(run)?, expected_hash)
    }
    fn review_omissions(&self, run: &Run) -> Result<Vec<Omission>, String> {
        agent_workspace::review_omissions(self.checked_snapshot(run)?)
    }
    fn delete_run(&self, run: &Run) -> Result<(), String> {
        delete_owned_run(&self.directory, &run.id)
    }
}

/// Owns a newly launched helper, never the editor's shared WSL connection.
pub struct WslRuntime {
    selected: NativeRuntime,
    client: Arc<crate::wsl::Client>,
    distro: String,
    source: String,
}
impl WslRuntime {
    pub fn new(
        registry: Arc<Registry>,
        metadata_directory: PathBuf,
        spec: &StartSpec,
        dedicated_client: crate::wsl::Client,
    ) -> Result<Self, String> {
        let (distro, source) =
            crate::wsl::parse_public_root(&spec.workspace).ok_or("Select a WSL project first.")?;
        let selected = NativeRuntime::for_runtime(
            registry,
            metadata_directory,
            spec,
            &format!("wsl:{distro}"),
        )?;
        Ok(Self {
            selected,
            client: Arc::new(dedicated_client),
            distro,
            source,
        })
    }
    pub fn for_recovery(
        registry: Arc<Registry>,
        metadata_directory: PathBuf,
        spec: &StartSpec,
        dedicated_client: crate::wsl::Client,
    ) -> Result<Self, String> {
        let (distro, source) =
            crate::wsl::parse_public_root(&spec.workspace).ok_or("Select a WSL project first.")?;
        Ok(Self {
            selected: NativeRuntime::for_recovery(registry, metadata_directory)?,
            client: Arc::new(dedicated_client),
            distro,
            source,
        })
    }
    fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        args: serde_json::Value,
        seconds: u64,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<T, String> {
        let done = Arc::new(AtomicBool::new(false));
        let watcher = cancel.as_ref().map(|cancel| {
            let (cancel, done, client) = (cancel.clone(), done.clone(), self.client.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if cancel.load(Ordering::Acquire) {
                        let _ = client.stop();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            })
        });
        let result = self.client.call_timeout(method, args, seconds);
        if result.is_err()
            && matches!(
                method,
                "agent_chat" | "agent_execute" | "agent_prepare" | "agent_subscription_status"
            )
        {
            // A timeout is not evidence that the process stopped. End this helper before returning.
            let cleanup = self.client.stop();
            done.store(true, Ordering::Release);
            if let Some(watcher) = watcher {
                let _ = watcher.join();
            }
            cleanup.map_err(|e| format!("Run cleanup could not be confirmed: {e}"))?;
            return Err(result.err().unwrap_or_else(|| "Run failed.".into()));
        }
        done.store(true, Ordering::Release);
        if let Some(watcher) = watcher {
            let _ = watcher.join();
        }
        if let Some(cancel) = cancel {
            if method == "agent_chat" {
                self.client
                    .stop()
                    .map_err(|e| format!("Run cleanup could not be confirmed: {e}"))?;
            }
            // Keep a completed chat reply even when Stop raced its arrival.
            // Transport errors above still require confirmed helper cleanup.
            if method != "agent_chat" {
                cancelled(&cancel)?;
            }
        }
        serde_json::from_value(result?)
            .map_err(|_| "WSL returned an invalid orchestration response.".into())
    }
}
impl Runtime for WslRuntime {
    fn preflight(&self, spec: &StartSpec) -> Result<String, String> {
        self.selected.current()?;
        if crate::wsl::parse_public_root(&spec.workspace)
            != Some((self.distro.clone(), self.source.clone()))
        {
            return Err("WSL runtime project changed.".into());
        }
        for account_id in spec.workflow.steps.iter().flat_map(|step| {
            std::iter::once(&step.account_id).chain(step.fallback_account_ids.iter())
        }) {
            if !self.selected.accounts.contains_key(account_id) {
                return Err("Workflow account was not selected.".into());
            }
        }
        let _: bool = self.call("agent_preflight", serde_json::json!({"source":self.source,"accounts":self.selected.accounts.values().collect::<Vec<_>>()}), 75, None)?;
        Ok(self.selected.fingerprint.clone())
    }
    fn prepare(&self, run: &Run, cancel: Arc<AtomicBool>) -> Result<Snapshot, String> {
        self.selected.current()?;
        cancelled(&cancel)?;
        self.call(
            "agent_prepare",
            serde_json::json!({"id":run.id,"source":self.source}),
            300,
            Some(cancel),
        )
    }
    fn execute(
        &self,
        run: &Run,
        step: &Step,
        cancel: Arc<AtomicBool>,
        emit: &(dyn Fn(Event) + Send + Sync),
    ) -> Result<StepOutput, String> {
        self.execute_checked(run, step, cancel, emit)
            .map_err(|failure| failure.message)
    }
    fn execute_checked(
        &self,
        run: &Run,
        step: &Step,
        cancel: Arc<AtomicBool>,
        emit: &(dyn Fn(Event) + Send + Sync),
    ) -> Result<StepOutput, ExecutionFailure> {
        self.selected.current()?;
        cancelled(&cancel)?;
        let account = self
            .selected
            .accounts
            .get(&step.account_id)
            .ok_or("Selected account unavailable.")?;
        // Environment credentials are resolved in Linux, never from Windows's environment.
        let key = if account.auth_mode == "api-key" {
            self.selected.registry.get_secret(&account.id)?
        } else {
            None
        };
        self.selected.current()?;
        let value: serde_json::Value = self.call(
            "agent_execute",
            serde_json::json!({"run":run,"step":step,"account":account,"key":key,"source":self.source,"baseline":baseline_digest(snapshot(run)?)?}),
            step.timeout_seconds.saturating_add(120).min(86520),
            Some(cancel),
        )?;
        if let Some(events) = value.get("events") {
            for event in serde_json::from_value::<Vec<Event>>(events.clone())
                .map_err(|_| "Invalid WSL events.")?
            {
                emit(event);
            }
        }
        if let Some(failure) = value.get("failure") {
            return Err(serde_json::from_value(failure.clone())
                .map_err(|_| ExecutionFailure::from("Invalid WSL failure classification."))?);
        }
        if let Some(error) = value["error"].as_str() {
            return Err(error.into());
        }
        serde_json::from_value(value["output"].clone())
            .map_err(|_| ExecutionFailure::from("Invalid WSL step output."))
    }
    fn fallback_subscription(
        &self,
        run: &Run,
        account_id: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<SubscriptionStatus, String> {
        self.selected.current()?;
        let account = self
            .selected
            .accounts
            .get(account_id)
            .ok_or("Fallback account was not selected for this run.")?;
        let status = self.call(
            "agent_subscription_status",
            serde_json::json!({"id":run.id,"source":self.source,
            "baseline":baseline_digest(snapshot(run)?)?,"account":account}),
            45,
            Some(cancel),
        )?;
        self.selected.current()?;
        Ok(status)
    }
    fn changes(&self, run: &Run) -> Result<Vec<Change>, String> {
        self.call("agent_changes", serde_json::json!({"id":run.id,"source":self.source,"baseline":baseline_digest(snapshot(run)?)?}), 75, None)
    }
    fn hash(&self, run: &Run) -> Result<String, String> {
        self.call("agent_hash", serde_json::json!({"id":run.id,"source":self.source,"baseline":baseline_digest(snapshot(run)?)?}), 75, None)
    }
    fn apply(&self, run: &Run, expected_hash: &str) -> Result<ApplyReport, String> {
        self.call(
            "agent_apply",
            serde_json::json!({"id":run.id,"expected":expected_hash,"source":self.source,
                "baseline":baseline_digest(snapshot(run)?)?}),
            300,
            None,
        )
    }
    fn apply_checked(&self, run: &Run, expected_hash: &str) -> Result<ApplyReport, ApplyFailure> {
        let baseline = snapshot(run)
            .and_then(baseline_digest)
            .map_err(|message| ApplyFailure {
                message,
                phase: agent_workspace::ApplyPhase::Refused,
            })?;
        // Transport failures cannot prove whether the remote receipt was created.
        self.call::<Result<ApplyReport, ApplyFailure>>("agent_apply_checked",
            serde_json::json!({"id":run.id,"expected":expected_hash,"source":self.source,"baseline":baseline}),
            300, None).map_err(|message| ApplyFailure { message, phase: agent_workspace::ApplyPhase::Unknown })?
    }
    fn preflight_apply(&self, run: &Run, expected_hash: &str) -> Result<Vec<String>, String> {
        self.call("agent_preflight_apply", serde_json::json!({"id":run.id,
            "source":self.source,"baseline":baseline_digest(snapshot(run)?)?,"expected":expected_hash}), 75, None)
    }
    fn review_omissions(&self, run: &Run) -> Result<Vec<Omission>, String> {
        self.call(
            "agent_review_omissions",
            serde_json::json!({"id":run.id,"source":self.source,"baseline":baseline_digest(snapshot(run)?)?}),
            75,
            None,
        )
    }
    fn delete_run(&self, run: &Run) -> Result<(), String> {
        let _: bool = self.call("agent_delete", serde_json::json!({"id":run.id}), 75, None)?;
        Ok(())
    }
    fn recover(&self, run: &Run) -> Result<RecoveryReport, String> {
        self.call(
            "agent_recover",
            serde_json::json!({"id":run.id,"source":self.source,"baseline":baseline_digest(snapshot(run)?)?}),
            300,
            None,
        )
    }
}

#[cfg(target_os = "linux")]
fn helper_directory() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let home = std::env::var_os("HOME").ok_or("Linux home unavailable.")?;
    let path = PathBuf::from(home).join(".local/share/ax/runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .map_err(|e| e.to_string())?;
    if fs::symlink_metadata(&path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Run storage cannot be a symlink.".into());
    }
    fs::canonicalize(path).map_err(|e| e.to_string())
}
#[cfg(target_os = "linux")]
fn helper_snapshot(id: &str) -> Result<Snapshot, String> {
    run_id(id)?;
    let directory = helper_directory()?.join(id);
    let path = directory.join("snapshot.json");
    if fs::metadata(&path)
        .map_err(|_| "Saved run snapshot is unavailable.")?
        .len()
        > 4 * 1024 * 1024
    {
        return Err("Saved snapshot is oversized.".into());
    }
    let s: Snapshot = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|_| "Saved snapshot is invalid.")?;
    if s.directory != directory || s.isolated != directory.join("work") {
        return Err("Saved snapshot location changed.".into());
    }
    Ok(s)
}
#[cfg(target_os = "linux")]
fn bound_snapshot(id: &str, args: &serde_json::Value) -> Result<Snapshot, String> {
    let s = helper_snapshot(id)?;
    validate_apply_binding(
        &s,
        Path::new(
            args["source"]
                .as_str()
                .ok_or("Missing original project binding.")?,
        ),
        args["baseline"]
            .as_str()
            .ok_or("Missing baseline binding.")?,
    )?;
    Ok(s)
}
fn validate_apply_binding(s: &Snapshot, source: &Path, baseline: &str) -> Result<(), String> {
    if fs::canonicalize(source).map_err(|_| "Original project unavailable.")? != s.source
        || baseline_digest(s)? != baseline
    {
        return Err("Saved snapshot no longer matches the original project and baseline approved by the host.".into());
    }
    Ok(())
}
#[cfg(target_os = "linux")]
fn helper_account(account: &Account, source: &Path) -> Result<(), String> {
    let distro =
        std::env::var("WSL_DISTRO_NAME").map_err(|_| "WSL distribution identity unavailable.")?;
    if account.runtime != format!("wsl:{distro}") {
        return Err("Account belongs to another runtime.".into());
    }
    if let Some(config) = &account.config_dir {
        outside(Path::new(config), source, &helper_directory()?)?;
    }
    if matches!(account.auth_mode.as_str(), "cli-current" | "cli-isolated") {
        let program = agent_process::resolve_builtin(&account.provider, source)?;
        outside(&program, source, &helper_directory()?)?;
    }
    Ok(())
}
/// Private pipe RPC; never logs arguments, provider transcripts or credentials.
#[cfg(target_os = "linux")]
pub fn helper_call(method: &str, args: &serde_json::Value) -> Result<serde_json::Value, String> {
    use serde_json::{json, Value};
    fn arg<'a>(v: &'a Value, name: &str) -> Result<&'a str, String> {
        v[name].as_str().ok_or_else(|| format!("Missing {name}."))
    }
    fn value<T: serde::Serialize>(v: T) -> Result<Value, String> {
        serde_json::to_value(v).map_err(|e| e.to_string())
    }
    match method {
        "agent_chat" => {
            let source =
                fs::canonicalize(arg(args, "source")?).map_err(|_| "WSL project unavailable.")?;
            let account: Account = serde_json::from_value(args["account"].clone())
                .map_err(|_| "Invalid chat account.")?;
            helper_account(&account, &source)?;
            let turn = serde_json::from_value(args["turn"].clone())
                .map_err(|_| "Invalid chat request.")?;
            value(chat_turn(
                &account,
                &source,
                turn,
                Arc::new(AtomicBool::new(false)),
            )?)
        }
        "agent_preflight" => {
            let source =
                fs::canonicalize(arg(args, "source")?).map_err(|_| "WSL project unavailable.")?;
            if !source.is_dir() || helper_directory()?.starts_with(&source) {
                return Err("Run storage must be outside the project.".into());
            }
            let accounts: Vec<Account> = serde_json::from_value(args["accounts"].clone())
                .map_err(|_| "Invalid accounts.")?;
            for account in accounts {
                helper_account(&account, &source)?;
            }
            Ok(json!(true))
        }
        "agent_prepare" => {
            let id = arg(args, "id")?;
            run_id(id)?;
            let s = agent_workspace::prepare(
                Path::new(arg(args, "source")?),
                &helper_directory()?.join(id),
            )?;
            value(s)
        }
        "agent_read_snapshot" => value(bound_snapshot(arg(args, "id")?, args)?),
        "agent_changes" => value(agent_workspace::changes(&bound_snapshot(
            arg(args, "id")?,
            args,
        )?)?),
        "agent_hash" => value(agent_workspace::review_fingerprint(&bound_snapshot(
            arg(args, "id")?,
            args,
        )?)?),
        "agent_apply_checked" => {
            let result = (|| -> Result<ApplyReport, ApplyFailure> {
                let refused = |message| ApplyFailure {
                    message,
                    phase: agent_workspace::ApplyPhase::Refused,
                };
                let s = helper_snapshot(arg(args, "id").map_err(refused)?).map_err(refused)?;
                validate_apply_binding(
                    &s,
                    Path::new(arg(args, "source").map_err(refused)?),
                    arg(args, "baseline").map_err(refused)?,
                )
                .map_err(refused)?;
                agent_workspace::apply_classified(&s, arg(args, "expected").map_err(refused)?)
                    .map_err(|failure| ApplyFailure {
                        message: failure.message,
                        phase: failure.phase,
                    })
            })();
            value(result)
        }
        "agent_apply" | "agent_preflight_apply" => {
            let s = helper_snapshot(arg(args, "id")?)?;
            validate_apply_binding(&s, Path::new(arg(args, "source")?), arg(args, "baseline")?)?;
            if method == "agent_apply" {
                value(agent_workspace::apply(&s, arg(args, "expected")?)?)
            } else {
                value(agent_workspace::preflight_apply(
                    &s,
                    arg(args, "expected")?,
                )?)
            }
        }
        "agent_review_omissions" => value(agent_workspace::review_omissions(&bound_snapshot(
            arg(args, "id")?,
            args,
        )?)?),
        "agent_delete" => {
            delete_owned_run(&helper_directory()?, arg(args, "id")?)?;
            Ok(json!(true))
        }
        "agent_recover" => {
            let s = bound_snapshot(arg(args, "id")?, args)?;
            if fs::canonicalize(arg(args, "source")?)
                .map_err(|_| "Original project unavailable.")?
                != s.source
            {
                return Err("Recovery original project does not match the snapshot.".into());
            }
            value(agent_workspace::recover(&s)?)
        }
        "agent_subscription_status" => {
            let s = bound_snapshot(arg(args, "id")?, args)?;
            let account: Account = serde_json::from_value(args["account"].clone())
                .map_err(|_| "Invalid fallback account.")?;
            helper_account(&account, &s.source)?;
            value(verify_subscription(
                &account,
                &s,
                Arc::new(AtomicBool::new(false)),
            )?)
        }
        "agent_execute" => {
            let mut run: Run =
                serde_json::from_value(args["run"].clone()).map_err(|_| "Invalid run.")?;
            let step: Step =
                serde_json::from_value(args["step"].clone()).map_err(|_| "Invalid step.")?;
            let account: Account =
                serde_json::from_value(args["account"].clone()).map_err(|_| "Invalid account.")?;
            let s = bound_snapshot(&run.id, args)?;
            let events = std::sync::Mutex::new(Vec::new());
            let emit = |event| {
                if let Ok(mut events) = events.lock() {
                    events.push(event);
                }
            };
            let output = (|| -> Result<StepOutput, ExecutionFailure> {
                helper_account(&account, &s.source)?;
                if account.id != step.account_id {
                    return Err("Step account does not match.".into());
                }
                run.workspace = s.source.to_string_lossy().into_owned();
                run.snapshot = Some(s);
                let env_key = if account.auth_mode == "env" {
                    Some(
                        std::env::var(
                            account
                                .env_key
                                .as_deref()
                                .ok_or("Missing environment name.")?,
                        )
                        .map_err(|_| "Linux API environment credential unavailable.")?,
                    )
                } else {
                    None
                };
                let key = env_key.as_deref().or_else(|| args["key"].as_str());
                execute_account_checked(
                    &account,
                    key,
                    &run,
                    &step,
                    Arc::new(AtomicBool::new(false)),
                    &emit,
                )
            })();
            let events = events.into_inner().map_err(|_| "Event lock failed.")?;
            Ok(match output {
                Ok(output) => json!({"output":output,"events":events}),
                Err(failure) => json!({"failure":failure,"events":events}),
            })
        }
        _ => Err("Unknown orchestration operation.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_engine::{RunState, Workflow};
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    struct Fixture {
        root: PathBuf,
        registry: Arc<Registry>,
        spec: StartSpec,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    fn fixture() -> Fixture {
        let root = std::env::temp_dir().join(format!(
            "ax-runtime-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("project")).unwrap();
        fs::write(root.join("project/a.txt"), "local uncommitted text").unwrap();
        let registry = Arc::new(Registry::open(root.join("accounts")).unwrap());
        registry
            .save(
                Account {
                    id: "test".into(),
                    name: "Test".into(),
                    provider: "openai".into(),
                    model: "test-model".into(),
                    endpoint: None,
                    auth_mode: "env".into(),
                    env_key: Some("AX_TEST_UNSET_KEY".into()),
                    config_dir: None,
                    runtime: "native".into(),
                },
                0,
            )
            .unwrap();
        let spec = StartSpec {
            workspace: root.join("project").to_string_lossy().into_owned(),
            task: "test".into(),
            workflow: Workflow {
                id: "test".into(),
                name: "Test".into(),
                steps: vec![Step {
                    id: "implement".into(),
                    name: "Implement".into(),
                    account_id: "test".into(),
                    fallback_account_ids: vec![],
                    instructions: "test".into(),
                    write: true,
                    timeout_seconds: 30,
                    max_turns: 1,
                    max_output_tokens: 100,
                }],
            },
        };
        Fixture {
            root,
            registry,
            spec,
        }
    }
    fn run(spec: &StartSpec) -> Run {
        Run {
            id: "run-1".into(),
            workspace: spec.workspace.clone(),
            task: spec.task.clone(),
            workflow: spec.workflow.clone(),
            state: RunState::Preparing,
            current_step: 0,
            review_round: 0,
            events: vec![],
            outputs: vec![],
            snapshot: None,
            changes: vec![],
            omissions: vec![],
            warnings: vec![],
            recovery_conflicts: vec![],
            account_progress: None,
            review_hash: None,
            runtime_fingerprint: String::new(),
            error: None,
            apply_receipt: None,
        }
    }
    #[test]
    fn native_prepare_and_approval_apply_keep_project_isolated() {
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        runtime.preflight(&f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        fs::write(
            run.snapshot.as_ref().unwrap().isolated.join("a.txt"),
            "agent change",
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(f.root.join("project/a.txt")).unwrap(),
            "local uncommitted text"
        );
        assert_eq!(runtime.changes(&run).unwrap().len(), 1);
        let hash = runtime.hash(&run).unwrap();
        runtime.apply(&run, &hash).unwrap();
        assert_eq!(
            fs::read_to_string(f.root.join("project/a.txt")).unwrap(),
            "agent change"
        );
        let listed = f.registry.list().unwrap();
        f.registry.delete("test", listed.revision).unwrap();
        let recovery =
            NativeRuntime::for_recovery(f.registry.clone(), f.root.join("runs")).unwrap();
        assert_eq!(recovery.recover(&run).unwrap().status, "committed");
        assert_eq!(
            fs::read_to_string(f.root.join("project/a.txt")).unwrap(),
            "agent change"
        );
    }
    #[test]
    fn registry_changes_block_frozen_runtime() {
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let listed = f.registry.list().unwrap();
        let mut account = listed.accounts[0].account.clone();
        account.name = "Changed".into();
        f.registry.save(account, listed.revision).unwrap();
        assert!(runtime.preflight(&f.spec).unwrap_err().contains("changed"));
    }
    #[test]
    fn wrong_runtime_and_private_snapshot_substitution_are_refused() {
        let f = fixture();
        let listed = f.registry.list().unwrap();
        let mut account = listed.accounts[0].account.clone();
        account.runtime = "wsl:Arch".into();
        f.registry.save(account.clone(), listed.revision).unwrap();
        assert!(NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).is_err());
        account.runtime = "native".into();
        f.registry
            .save(account, f.registry.list().unwrap().revision)
            .unwrap();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        run.snapshot.as_mut().unwrap().directory = f.root.clone();
        assert!(runtime.hash(&run).is_err());
    }
    #[test]
    fn project_path_entries_and_configuration_are_refused() {
        let f = fixture();
        let original = f.root.join("project");
        let isolated = f.root.join("isolated");
        fs::create_dir_all(&isolated).unwrap();
        assert!(outside(&original, &original, &isolated).is_err());
        let path = std::env::join_paths([
            original.clone(),
            isolated.clone(),
            f.root.join("accounts"),
            PathBuf::from("."),
        ])
        .unwrap()
        .into_string()
        .unwrap();
        let sanitized = trusted_path(&path, &original, &isolated).unwrap();
        assert_eq!(
            std::env::split_paths(&sanitized).collect::<Vec<_>>(),
            vec![f.root.join("accounts")]
        );
    }
    #[test]
    fn cancellation_clock_stops_without_changing_parent_flag_on_timeout() {
        let parent = Arc::new(AtomicBool::new(false));
        let clock = ExecutionClock::start(parent.clone(), 0);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(clock.cancel.load(Ordering::Acquire));
        assert!(clock.expired.load(Ordering::Acquire));
        assert!(!parent.load(Ordering::Acquire));
    }
    #[test]
    fn host_binding_rejects_redirected_source_or_modified_baseline() {
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let s = runtime
            .prepare(&run(&f.spec), Arc::new(AtomicBool::new(false)))
            .unwrap();
        let digest = baseline_digest(&s).unwrap();
        validate_apply_binding(&s, &s.source, &digest).unwrap();
        let mut modified = s.clone();
        modified.baseline.insert("a.txt".into(), "forged".into());
        assert!(validate_apply_binding(&modified, &s.source, &digest).is_err());
        modified = s.clone();
        modified.source = fs::canonicalize(&f.root).unwrap();
        assert!(validate_apply_binding(&modified, &s.source, &digest).is_err());
    }
    #[test]
    fn artifact_apply_and_delete_need_no_provider_account() {
        let f = fixture();
        let directory = f.root.join("runs");
        let runtime = NativeRuntime::new(f.registry.clone(), directory.clone(), &f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        fs::write(
            run.snapshot.as_ref().unwrap().isolated.join("a.txt"),
            "reviewed",
        )
        .unwrap();
        let hash = runtime.hash(&run).unwrap();
        let recovery = NativeRuntime::for_recovery(f.registry.clone(), directory.clone()).unwrap();
        assert!(recovery.accounts.is_empty());
        recovery.preflight_apply(&run, &hash).unwrap();
        recovery.apply(&run, &hash).unwrap();
        recovery.delete_run(&run).unwrap();
        assert!(!directory.join(&run.id).exists());
        assert_eq!(
            fs::read_to_string(f.root.join("project/a.txt")).unwrap(),
            "reviewed"
        );
        assert!(delete_owned_run(&directory, "../project").is_err());
    }
    #[cfg(unix)]
    #[test]
    fn deleting_private_run_refuses_directory_symlink() {
        let f = fixture();
        let directory = f.root.join("runs");
        fs::create_dir(&directory).unwrap();
        std::os::unix::fs::symlink(f.root.join("project"), directory.join("run-1")).unwrap();
        assert!(delete_owned_run(&directory, "run-1").is_err());
        assert!(f.root.join("project/a.txt").exists());
    }
    #[test]
    fn chat_partial_keeps_recent_utf8_text() {
        let text = format!("{}latest result!", "界".repeat(5000));
        let output = recent_public(&text);
        assert!(output.len() <= 4025);
        assert!(output.starts_with("[earlier text truncated]\n"));
        assert!(output.ends_with("latest result!"));
        assert_eq!(recent_public("short reply"), "short reply");
    }
    #[test]
    fn public_failure_excerpt_is_bounded_on_utf8_boundary() {
        let output = bounded_public(&"界".repeat(5000));
        assert!(output.len() < 8220);
        assert!(output.ends_with("[truncated]"));
    }
    #[test]
    fn checked_apply_refusal_is_explicit_and_leaves_original_unchanged() {
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        let s = run.snapshot.as_ref().unwrap();
        fs::write(s.isolated.join("a.txt"), "changed").unwrap();
        let error = runtime.apply_checked(&run, "stale-hash").unwrap_err();
        assert!(matches!(error.phase, agent_workspace::ApplyPhase::Refused));
        assert!(!s.directory.join("apply-receipt.json").exists());
        assert_ne!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "changed"
        );
        runtime
            .apply_checked(&run, &runtime.hash(&run).unwrap())
            .unwrap();
    }
    #[test]
    fn unrelated_account_changes_do_not_invalidate_selected_accounts() {
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let original = runtime.preflight(&f.spec).unwrap();
        let list = f.registry.list().unwrap();
        let mut unrelated = list.accounts[0].account.clone();
        unrelated.id = "other".into();
        unrelated.auth_mode = "api-key".into();
        unrelated.env_key = None;
        f.registry.save(unrelated, list.revision).unwrap();
        f.registry.put_secret("other", "dummy-not-a-key").unwrap();
        assert_eq!(runtime.preflight(&f.spec).unwrap(), original);
        let reopened =
            NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        assert_eq!(reopened.preflight(&f.spec).unwrap(), original);
    }
    #[test]
    fn selected_secret_rotation_changes_fingerprint_without_persisting_secret() {
        let f = fixture();
        let list = f.registry.list().unwrap();
        let mut selected = list.accounts[0].account.clone();
        selected.auth_mode = "api-key".into();
        selected.env_key = None;
        f.registry.save(selected, list.revision).unwrap();
        f.registry.put_secret("test", "dummy-one").unwrap();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let first = runtime.preflight(&f.spec).unwrap();
        f.registry.put_secret("test", "dummy-two").unwrap();
        assert!(runtime.preflight(&f.spec).is_err());
        let next = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        assert_ne!(next.preflight(&f.spec).unwrap(), first);
        let metadata = fs::read_to_string(f.root.join("accounts/accounts.json")).unwrap();
        assert!(!metadata.contains("dummy-"));
    }
    #[test]
    fn prompt_budget_retains_task_instructions_and_latest_findings() {
        let f = fixture();
        let mut run = run(&f.spec);
        run.task = "TASK".repeat(8192);
        let mut step = run.workflow.steps[0].clone();
        step.instructions = "ROLE".repeat(8192);
        step.write = false;
        for n in 0..12 {
            run.outputs.push(StepOutput {
                step_id: format!("step-{n}"),
                text: format!("{}LATEST_FINDING_{n}", "界".repeat(340000)),
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: None,
                review_passed: None,
            });
        }
        let text = prompt(&run, &step);
        assert!(text.len() <= 256 * 1024);
        assert!(text.contains(&run.task));
        assert!(text.contains(&step.instructions));
        assert!(text.contains("LATEST_FINDING_11"));
        assert!(!text.contains("LATEST_FINDING_0"));
        assert!(text.contains("truncated"));
        assert!(text.ends_with("AX_REVIEW_FAIL.\n"));
    }
    #[test]
    fn deleting_private_run_respects_apply_recovery_lock() {
        let f = fixture();
        let directory = f.root.join("runs");
        let runtime = NativeRuntime::new(f.registry.clone(), directory.clone(), &f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        let target = directory.join(&run.id);
        let lock = agent_workspace::lock_run(&target).unwrap();
        assert!(runtime.delete_run(&run).is_err());
        assert!(target.join("snapshot.json").exists());
        drop(lock);
        runtime.delete_run(&run).unwrap();
        assert!(!target.exists());
    }
    #[test]
    fn billing_requires_verified_subscription_not_api_or_ambiguous_status() {
        fn result(stdout: &str, stderr: &str) -> agent_process::ProcessResult {
            agent_process::ProcessResult {
                exit_code: 0,
                stdout: stdout.into(),
                stderr: stderr.into(),
                cancelled: false,
            }
        }
        let verified = result(
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","apiKeySource":"none","apiProvider":"firstParty","email":"dummy@example.invalid"}"#,
            "",
        );
        assert!(matches!(
            billing_from_status("claude", &verified),
            SubscriptionStatus::VerifiedSubscription
        ));
        for text in [
            r#"{"loggedIn":true,"authMethod":"api_key","subscriptionType":"pro"}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":null}"#,
            r#"{"loggedIn":false,"authMethod":"claude.ai","subscriptionType":"max"}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","apiProvider":"firstParty","apiKeySource":"apiKeyHelper"}"#,
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro"}"#,
            "not-json",
        ] {
            assert!(matches!(
                billing_from_status("claude", &result(text, "")),
                SubscriptionStatus::RequiresApproval(_)
            ));
        }
        assert!(matches!(
            billing_from_status("codex", &result("", "Logged in using ChatGPT\n")),
            SubscriptionStatus::VerifiedSubscription
        ));
        for text in [
            "Logged in using an API key",
            "Logged in using ChatGPT\nEffective authentication: API key",
            "Logged in using access token",
            "",
        ] {
            assert!(matches!(
                billing_from_status("codex", &result("", text)),
                SubscriptionStatus::RequiresApproval(_)
            ));
        }
        let mut failed = verified;
        failed.exit_code = 1;
        assert!(matches!(
            billing_from_status("claude", &failed),
            SubscriptionStatus::RequiresApproval(_)
        ));
    }
    #[test]
    fn fallback_accounts_are_frozen_and_runtime_validated() {
        let mut f = fixture();
        let listed = f.registry.list().unwrap();
        let mut other = listed.accounts[0].account.clone();
        other.id = "fallback".into();
        f.registry.save(other.clone(), listed.revision).unwrap();
        f.spec.workflow.steps[0].fallback_account_ids = vec!["fallback".into()];
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        assert!(runtime.accounts.contains_key("fallback"));
        other.model = "changed-model".into();
        f.registry
            .save(other.clone(), f.registry.list().unwrap().revision)
            .unwrap();
        assert!(runtime.preflight(&f.spec).is_err());
        other.runtime = "wsl:Other".into();
        f.registry
            .save(other, f.registry.list().unwrap().revision)
            .unwrap();
        assert!(NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).is_err());
    }
    #[test]
    fn api_fallback_requires_approval_without_a_status_process() {
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        assert!(matches!(
            runtime
                .fallback_subscription(&run, "test", Arc::new(AtomicBool::new(false)))
                .unwrap(),
            SubscriptionStatus::RequiresApproval(_)
        ));
    }
    #[cfg(unix)]
    #[test]
    fn auth_status_standins_do_not_need_provider_credentials() {
        for (provider, script, verified) in [
            ("claude", "printf '%s' '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"subscriptionType\":\"max\",\"apiProvider\":\"firstParty\",\"apiKeySource\":\"none\"}'", true),
            ("claude", "printf '%s' '{\"loggedIn\":true,\"authMethod\":\"api_key\"}'", false),
            ("codex", "printf '%s' 'Logged in using ChatGPT' >&2", true),
            ("codex", "printf '%s' 'Logged in using an API key' >&2", false),
        ] {
            let request = agent_process::Request { program: "/bin/sh".into(), args: vec!["-c".into(), script.into()],
                cwd: std::env::temp_dir(), env: BTreeMap::new(), remove_env: vec![], stdin: String::new(), timeout_seconds: 5 };
            let result = agent_process::run(request, Arc::new(AtomicBool::new(false))).unwrap();
            assert_eq!(matches!(billing_from_status(provider, &result), SubscriptionStatus::VerifiedSubscription), verified);
        }
    }
    #[test]
    fn typed_api_quota_reaches_runtime_without_error_body() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if std::time::Instant::now() < end => {
                        std::thread::sleep(std::time::Duration::from_millis(10))
                    }
                    Err(error) => panic!("mock server: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let _ = stream.read(&mut [0; 8192]);
            let body =
                r#"{"error":{"code":"insufficient_quota","message":"PRIVATE MOCK ERROR BODY"}}"#;
            write!(stream, "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let f = fixture();
        let runtime = NativeRuntime::new(f.registry.clone(), f.root.join("runs"), &f.spec).unwrap();
        let mut run = run(&f.spec);
        run.snapshot = Some(
            runtime
                .prepare(&run, Arc::new(AtomicBool::new(false)))
                .unwrap(),
        );
        let mut account = runtime.accounts["test"].clone();
        account.endpoint = Some(endpoint);
        account.provider = "openai-compatible".into();
        let failure = execute_account_checked(
            &account,
            Some("dummy-not-real"),
            &run,
            &run.workflow.steps[0],
            Arc::new(AtomicBool::new(false)),
            &|_| {},
        )
        .unwrap_err();
        server.join().unwrap();
        assert!(matches!(failure.kind, agent_cli::FailureKind::Quota));
        assert!(!failure.message.contains("PRIVATE"));
    }
}

fn collect_cli(
    account: &Account,
    request: agent_process::Request,
    cancel: Arc<AtomicBool>,
    mut partial: impl FnMut(&str),
) -> Result<agent_cli::AgentResult, agent_cli::CliFailure> {
    let collected = Arc::new(Mutex::new(agent_cli::StreamCollector::new(
        &account.provider,
    )));
    let sink = collected.clone();
    let process = agent_process::run_with_lines(
        request,
        cancel.clone(),
        Arc::new(move |stream, line| match stream {
            agent_process::Stream::Stdout => sink.lock().unwrap().push(line),
            agent_process::Stream::OversizedStdout => sink.lock().unwrap().push_oversized(line),
            agent_process::Stream::Stderr => {}
        }),
    );
    // run_with_lines returns only after supervised process cleanup has completed.
    let collector = collected.lock().unwrap();
    let result = process
        .map_err(|message| agent_cli::CliFailure {
            message,
            kind: agent_cli::FailureKind::Other,
        })
        .and_then(|process| collector.finish_detailed(process));
    if result.is_err() {
        if let Some(text) = collector.public_text() {
            partial(text);
        }
    }
    result
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatTurn {
    pub prompt: String,
    pub write: bool,
    pub allow_paid: bool,
}
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", content = "text", rename_all = "camelCase")]
pub enum ChatAnswer {
    Answer(String),
    Quota(String),
    Failure { message: String, partial: String },
    Approval(String),
}

pub fn chat_turn(
    account: &Account,
    workspace: &Path,
    turn: ChatTurn,
    cancel: Arc<AtomicBool>,
) -> Result<ChatAnswer, String> {
    cancelled(&cancel)?;
    if turn.prompt.trim().is_empty() || turn.prompt.len() > 196608 {
        return Err("Chat message is empty or exceeds the context limit.".into());
    }
    let source = fs::canonicalize(workspace).map_err(|_| "Chat workspace unavailable.")?;
    let mut request = agent_cli::build_request(account, &source, &turn.prompt, turn.write, 600)?;
    outside(&request.program, &source, &source)?;
    for (name, value) in &mut request.env {
        if name.eq_ignore_ascii_case("PATH") {
            *value = trusted_path(value, &source, &source)?;
        }
    }
    if !turn.allow_paid {
        // An empty working directory avoids project settings during login checks.
        // Do not treat the whole temp tree as the project (profiles may be under it).
        let base = std::env::temp_dir();
        outside(&base, &source, &source).map_err(|_|"The system temporary directory is inside the selected project. Open a narrower project folder.")?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = base.join(format!("ax-status-{}-{stamp}", std::process::id()));
        #[allow(unused_mut)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .map_err(|_| "Could not create a temporary login-check folder.")?;
        let login = check_login(account, &source, &source, &dir, cancel.clone());
        let _ = fs::remove_dir(&dir);
        if let SubscriptionStatus::RequiresApproval(reason) = login? {
            return Ok(ChatAnswer::Approval(reason));
        }
    }
    cancelled(&cancel)?;
    let mut partial = String::new();
    let result = collect_cli(account, request, cancel.clone(), |text| {
        partial = recent_public(text)
    });
    match result {
        Ok(answer) => Ok(ChatAnswer::Answer(answer.output)),
        Err(e) if e.kind == agent_cli::FailureKind::Quota => Ok(ChatAnswer::Quota(partial)),
        Err(e) => Ok(ChatAnswer::Failure {
            message: e.message,
            partial,
        }),
    }
}
impl WslRuntime {
    pub fn chat_turn(
        &self,
        account: &Account,
        turn: ChatTurn,
        cancel: Arc<AtomicBool>,
    ) -> Result<ChatAnswer, String> {
        cancelled(&cancel)?;
        self.call(
            "agent_chat",
            serde_json::json!({"source":self.source,"account":account,"turn":turn}),
            660,
            Some(cancel),
        )
    }
}
