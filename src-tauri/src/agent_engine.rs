//! Durable orchestration. Runtime implementations own provider calls and guarded filesystem changes.
//! Persist only public results; never pass credentials or provider reasoning to this module.
use crate::agent_workspace::{ApplyReport, Change, Omission, RecoveryReport, Snapshot};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
const STORE_LIMIT: usize = 32 * 1024 * 1024;
const CHANGES_LIMIT: usize = 8 * 1024 * 1024;
static SERIAL: AtomicU64 = AtomicU64::new(0);
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Step {
    pub id: String,
    pub name: String,
    pub account_id: String,
    #[serde(default)]
    pub fallback_account_ids: Vec<String>,
    pub instructions: String,
    pub write: bool,
    pub timeout_seconds: u64,
    pub max_turns: u32,
    pub max_output_tokens: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub steps: Vec<Step>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartSpec {
    pub workspace: String,
    pub task: String,
    pub workflow: Workflow,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RunState {
    Preparing,
    Running,
    Pausing,
    Paused,
    Cancelling,
    Cancelled,
    Interrupted,
    Failed,
    AwaitingApproval,
    ReviewFailed,
    AccountRequired,
    Deleting,
    DeletionIncomplete,
    Applying,
    RecoveryRequired,
    Recovering,
    Applied,
    Rejected,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub kind: String,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepOutput {
    pub step_id: String,
    pub text: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub review_passed: Option<bool>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountProgress {
    pub step_id: String,
    pub selected_account_id: String,
    pub attempted_account_ids: Vec<String>,
    pub exhausted_account_ids: Vec<String>,
    pub pending_account_id: Option<String>,
    pub pending_reason: Option<String>,
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default)]
    pub read_only_baseline: Option<String>,
}
pub use crate::agent_cli::FailureKind;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionFailure {
    pub kind: FailureKind,
    pub message: String,
}
impl From<String> for ExecutionFailure {
    fn from(message: String) -> Self {
        Self {
            kind: FailureKind::Other,
            message,
        }
    }
}
impl From<&str> for ExecutionFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubscriptionStatus {
    VerifiedSubscription,
    RequiresApproval(String),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub workspace: String,
    pub task: String,
    pub workflow: Workflow,
    pub state: RunState,
    pub current_step: usize,
    #[serde(default)]
    pub review_round: u32,
    #[serde(default)]
    pub account_progress: Option<AccountProgress>,
    pub events: Vec<Event>,
    pub outputs: Vec<StepOutput>,
    pub snapshot: Option<Snapshot>,
    pub changes: Vec<Change>,
    #[serde(default)]
    pub omissions: Vec<Omission>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub recovery_conflicts: Vec<String>,
    pub review_hash: Option<String>,
    pub runtime_fingerprint: String,
    pub error: Option<String>,
    pub apply_receipt: Option<PathBuf>,
}
/// Trusted workspace phase classification; unknown transport/panic outcomes require recovery.
pub use crate::agent_workspace::{ApplyFailure, ApplyPhase};
/// An instance must hold immutable resolved accounts. Fingerprints must change when account config,
/// registry revision or credential generation changes, but must never contain secret values.
pub trait Runtime: Send + Sync + 'static {
    fn preflight(&self, spec: &StartSpec) -> Result<String, String>;
    fn prepare(&self, run: &Run, cancel: Arc<AtomicBool>) -> Result<Snapshot, String>;
    fn execute(
        &self,
        run: &Run,
        step: &Step,
        cancel: Arc<AtomicBool>,
        emit: &(dyn Fn(Event) + Send + Sync),
    ) -> Result<StepOutput, String>;
    fn execute_checked(
        &self,
        run: &Run,
        step: &Step,
        cancel: Arc<AtomicBool>,
        emit: &(dyn Fn(Event) + Send + Sync),
    ) -> Result<StepOutput, ExecutionFailure> {
        self.execute(run, step, cancel, emit)
            .map_err(|message| ExecutionFailure {
                kind: FailureKind::Other,
                message,
            })
    }
    fn fallback_subscription(
        &self,
        _run: &Run,
        _account_id: &str,
        _cancel: Arc<AtomicBool>,
    ) -> Result<SubscriptionStatus, String> {
        Ok(SubscriptionStatus::RequiresApproval(
            "Subscription billing could not be verified".into(),
        ))
    }
    fn changes(&self, run: &Run) -> Result<Vec<Change>, String>;
    fn hash(&self, run: &Run) -> Result<String, String>;
    /// Must recheck expected hash at the mutation boundary AND original baselines; no implicit approval.
    fn apply(&self, run: &Run, expected_hash: &str) -> Result<ApplyReport, String>;
    fn apply_checked(&self, run: &Run, expected_hash: &str) -> Result<ApplyReport, ApplyFailure> {
        self.apply(run, expected_hash)
            .map_err(|message| ApplyFailure {
                message,
                phase: ApplyPhase::Unknown,
            })
    }
    fn preflight_apply(&self, _run: &Run, _expected_hash: &str) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    fn review_omissions(&self, run: &Run) -> Result<Vec<Omission>, String> {
        Ok(run
            .snapshot
            .as_ref()
            .map(|s| s.omissions.clone())
            .unwrap_or_default())
    }
    fn delete_run(&self, _run: &Run) -> Result<(), String> {
        Err("Private run deletion is not supported by this runtime".into())
    }
    fn recover(&self, _run: &Run) -> Result<RecoveryReport, String> {
        Err("Apply recovery is not supported by this runtime".into())
    }
}
struct Control {
    id: String,
    cancel: Arc<AtomicBool>,
    pause: AtomicBool,
}
struct State {
    runs: BTreeMap<String, Run>,
    active: Option<Arc<Control>>,
}
struct Inner {
    directory: PathBuf,
    state: Mutex<State>,
}
#[derive(Clone)]
pub struct Engine(Arc<Inner>);
fn bounded(text: &str, limit: usize) -> String {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].into()
}
fn event(run: &mut Run, kind: &str, message: &str) {
    run.events.push(Event {
        kind: bounded(kind, 64),
        message: bounded(message, 4096),
    });
    if run.events.len() > 500 {
        run.events.remove(0);
    }
}
fn active_state(state: &RunState) -> bool {
    matches!(
        state,
        RunState::Preparing
            | RunState::Running
            | RunState::Pausing
            | RunState::Cancelling
            | RunState::Applying
            | RunState::Recovering
            | RunState::Deleting
    )
}
fn validate(spec: &StartSpec) -> Result<(), String> {
    if spec.workspace.is_empty()
        || spec.workspace.len() > 8192
        || spec.task.trim().is_empty()
        || spec.task.len() > 32768
    {
        return Err("Workspace or task exceeds its limits.".into());
    }
    if spec.workflow.steps.is_empty()
        || spec.workflow.steps.len() > 12
        || spec.workflow.id.len() > 128
        || spec.workflow.name.len() > 256
    {
        return Err("Workflow needs 1 to 12 bounded steps.".into());
    }
    let mut ids = std::collections::HashSet::new();
    for step in &spec.workflow.steps {
        let mut pool = std::collections::HashSet::new();
        if step.fallback_account_ids.len() > 8
            || step.fallback_account_ids.iter().any(|id| {
                id.is_empty() || id.len() > 128 || id == &step.account_id || !pool.insert(id)
            })
        {
            return Err(
                "Fallback accounts must be unique, bounded, and exclude the primary account".into(),
            );
        }
        if step.id.is_empty()
            || step.id.len() > 128
            || !ids.insert(&step.id)
            || step.name.len() > 256
            || step.account_id.is_empty()
            || step.account_id.len() > 128
            || step.instructions.len() > 32768
            || step.timeout_seconds == 0
            || step.timeout_seconds > 86400
            || step.max_turns == 0
            || step.max_turns > 100
            || step.max_output_tokens == 0
            || step.max_output_tokens > 65536
        {
            return Err("A workflow step has invalid limits or a duplicate ID.".into());
        }
    }
    if spec.workflow.steps.last().unwrap().write {
        return Err("The last workflow step must be a read-only review.".into());
    }
    Ok(())
}
fn spec(run: &Run) -> StartSpec {
    StartSpec {
        workspace: run.workspace.clone(),
        task: run.task.clone(),
        workflow: run.workflow.clone(),
    }
}
impl Engine {
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, String> {
        let directory = directory.into();
        fs::create_dir_all(&directory).map_err(|_| "Cannot create workflow storage.")?;
        regular(&directory, true)?;
        let path = directory.join("runs.json");
        let mut runs: BTreeMap<String, Run> = if path.exists() {
            regular(&path, false)?;
            let metadata = fs::metadata(&path).map_err(|_| "Cannot inspect workflow storage.")?;
            if metadata.len() > STORE_LIMIT as u64 {
                return Err("Workflow storage exceeds 32 MiB; existing data was preserved.".into());
            }
            let bytes = fs::read(&path).map_err(|_| "Cannot read workflow storage.")?;
            serde_json::from_slice(&bytes)
                .map_err(|_| "Workflow storage is invalid; existing data was preserved.")?
        } else {
            BTreeMap::new()
        };
        if runs.len() > 100 {
            return Err("Workflow storage exceeds the run limit.".into());
        }
        for (id, run) in &mut runs {
            if id != &run.id || run.current_step > run.workflow.steps.len() || run.review_round > 2
            {
                return Err("Invalid persisted workflow state.".into());
            }
            validate(&spec(run))?;
            if let Some(progress) = &run.account_progress {
                let step = run
                    .workflow
                    .steps
                    .get(run.current_step)
                    .ok_or("Invalid account progress step")?;
                let allowed =
                    |id: &String| id == &step.account_id || step.fallback_account_ids.contains(id);
                if progress.step_id != step.id
                    || !allowed(&progress.selected_account_id)
                    || progress.attempted_account_ids.len() > 9
                    || progress.exhausted_account_ids.len() > 9
                    || progress.attempted_account_ids.iter().any(|id| !allowed(id))
                    || progress.exhausted_account_ids.iter().any(|id| !allowed(id))
                    || progress
                        .pending_account_id
                        .as_ref()
                        .is_some_and(|id| !allowed(id))
                    || progress
                        .pending_reason
                        .as_ref()
                        .is_some_and(|s| s.len() > 4096)
                {
                    return Err("Invalid persisted account progress".into());
                }
            }
            if run.state == RunState::AccountRequired && run.account_progress.is_none() {
                return Err("Missing persisted account decision".into());
            }

            if active_state(&run.state) {
                run.state = if matches!(run.state, RunState::Applying | RunState::Recovering) {
                    RunState::RecoveryRequired
                } else if run.state == RunState::Deleting {
                    RunState::DeletionIncomplete
                } else {
                    RunState::Interrupted
                };
                run.review_hash = None;
                event(
                    run,
                    "interrupted",
                    if run.state == RunState::RecoveryRequired {
                        "The app stopped during apply or recovery. Inspect the receipt and explicitly recover before continuing; no process or recovery was started."
                    } else if run.state == RunState::DeletionIncomplete {
                        "Private run deletion was interrupted. Only retrying Delete is allowed."
                    } else {
                        "The app stopped during this run. Resume manually; no process was restarted."
                    },
                );
            }
        }
        let engine = Self(Arc::new(Inner {
            directory,
            state: Mutex::new(State { runs, active: None }),
        }));
        {
            let state = engine.0.state.lock().unwrap();
            engine.persist(&state.runs)?;
        }
        Ok(engine)
    }
    fn persist(&self, runs: &BTreeMap<String, Run>) -> Result<(), String> {
        let data = serde_json::to_vec(runs).map_err(|_| "Cannot encode workflow state.")?;
        if data.len() > STORE_LIMIT {
            return Err("Workflow history exceeds 32 MiB. Nothing was overwritten.".into());
        }
        atomic_write(&self.0.directory, &data)
    }
    fn edit<T>(&self, f: impl FnOnce(&mut State) -> Result<T, String>) -> Result<T, String> {
        let mut state = self.0.state.lock().unwrap();
        let before = state.runs.clone();
        let active = state.active.clone();
        let result = f(&mut state).and_then(|result| {
            self.persist(&state.runs)?;
            Ok(result)
        });
        if result.is_err() {
            state.runs = before;
            state.active = active;
        }
        result
    }
    pub fn list(&self) -> Vec<Run> {
        self.0
            .state
            .lock()
            .unwrap()
            .runs
            .values()
            .cloned()
            .collect()
    }
    /// Polling returns metadata only; snapshots and diff bytes load on explicit review.
    pub fn summaries(&self) -> Vec<Run> {
        self.0
            .state
            .lock()
            .unwrap()
            .runs
            .values()
            .rev()
            .map(|r| {
                let mut workflow = r.workflow.clone();
                for step in &mut workflow.steps {
                    step.instructions.clear();
                }
                Run {
                    id: r.id.clone(),
                    workspace: r.workspace.clone(),
                    task: bounded(&r.task, 256),
                    workflow,
                    state: r.state.clone(),
                    current_step: r.current_step,
                    review_round: r.review_round,
                    account_progress: r.account_progress.clone(),
                    events: vec![],
                    outputs: vec![],
                    snapshot: None,
                    changes: vec![],
                    omissions: vec![],
                    warnings: r.warnings.clone(),
                    recovery_conflicts: r.recovery_conflicts.clone(),
                    review_hash: r.review_hash.clone(),
                    runtime_fingerprint: String::new(),
                    error: r.error.clone(),
                    apply_receipt: r.apply_receipt.clone(),
                }
            })
            .collect()
    }
    pub fn get(&self, id: &str) -> Result<Run, String> {
        self.0
            .state
            .lock()
            .unwrap()
            .runs
            .get(id)
            .cloned()
            .ok_or("Run not found.".into())
    }
    pub fn start(&self, input: StartSpec, runtime: Arc<dyn Runtime>) -> Result<Run, String> {
        validate(&input)?;
        let fingerprint = runtime.preflight(&input)?;
        if fingerprint.is_empty() || fingerprint.len() > 4096 {
            return Err("Runtime account fingerprint is invalid.".into());
        }
        let id = format!(
            "{}-{}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        );
        let run = Run {
            id: id.clone(),
            workspace: input.workspace,
            task: input.task,
            workflow: input.workflow,
            state: RunState::Preparing,
            current_step: 0,
            review_round: 0,
            account_progress: None,
            events: Vec::new(),
            outputs: Vec::new(),
            snapshot: None,
            changes: Vec::new(),
            omissions: Vec::new(),
            warnings: vec![],
            recovery_conflicts: vec![],
            review_hash: None,
            runtime_fingerprint: fingerprint,
            error: None,
            apply_receipt: None,
        };
        let control = Arc::new(Control {
            id: id.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        self.edit(|state| {
            if state.active.is_some() {
                return Err("Another workflow is active.".into());
            }
            if state.runs.len() >= 100 {
                return Err("Workflow history is full (100 runs).".into());
            }
            state.runs.insert(id.clone(), run.clone());
            state.active = Some(control.clone());
            Ok(())
        })?;
        self.launch(id, control, runtime);
        Ok(run)
    }
    fn launch(&self, id: String, control: Arc<Control>, runtime: Arc<dyn Runtime>) {
        let engine = self.clone();
        thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                engine.drive(&id, &control, runtime.as_ref())
            }));
            let failure = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error),
                Err(_) => Some("Workflow runtime stopped unexpectedly.".into()),
            };
            if let Some(error) = failure {
                let _ = engine.edit(|state| {
                    let run = state.runs.get_mut(&id).ok_or("Run not found.")?;
                    run.state = if control.cancel.load(Ordering::Acquire) {
                        RunState::Cancelled
                    } else {
                        RunState::Failed
                    };
                    run.error = Some(bounded(&error, 4096));
                    run.review_hash = None;
                    event(run, "failed", &error);
                    state.active = None;
                    Ok(())
                });
            }
        });
    }
    fn drive(&self, id: &str, control: &Control, runtime: &dyn Runtime) -> Result<(), String> {
        let mut run = self.get(id)?;
        if run.snapshot.is_none() {
            let snapshot = runtime.prepare(&run, control.cancel.clone())?;
            self.edit(|state| {
                state.runs.get_mut(id).unwrap().snapshot = Some(snapshot);
                Ok(())
            })?;
        }
        loop {
            if control.cancel.load(Ordering::Acquire) {
                return self.finish(
                    id,
                    RunState::Cancelled,
                    "Run cancelled after its process stopped.",
                );
            }
            if control.pause.load(Ordering::Acquire) {
                return self.finish(id, RunState::Paused, "Run paused between steps.");
            }
            run = self.get(id)?;
            if run.current_step == run.workflow.steps.len() {
                let hash = runtime.hash(&run)?;
                if run.review_hash.as_ref() != Some(&hash) {
                    return Err("Reviewed files changed. A new review is required.".into());
                }
                let changes = runtime.changes(&run)?;
                let omissions = runtime.review_omissions(&run)?;
                if serde_json::to_vec(&changes)
                    .map_err(|_| "Cannot encode changes.")?
                    .len()
                    > CHANGES_LIMIT
                {
                    return Err("Changes exceed the 8 MiB review limit; inspect the isolated copy manually.".into());
                }
                if control.cancel.load(Ordering::Acquire) {
                    return self.finish(id, RunState::Cancelled, "Run cancelled before approval.");
                }
                return self.edit(|state| {
                    let run = state.runs.get_mut(id).unwrap();
                    run.changes = changes;
                    run.omissions = omissions;
                    if control.cancel.load(Ordering::Acquire) {
                        run.state = RunState::Cancelled;
                        run.review_hash = None;
                        event(run, "cancelled", "Run cancelled before approval.");
                        state.active = None;
                        return Ok(());
                    }
                    if control.pause.load(Ordering::Acquire) {
                        run.state = RunState::Paused;
                        event(run, "paused", "Run paused before approval.");
                        state.active = None;
                        return Ok(());
                    }
                    run.state = RunState::AwaitingApproval;
                    event(
                        run,
                        "approval",
                        "Review passed. Human approval is required to apply these exact changes.",
                    );
                    state.active = None;
                    Ok(())
                });
            }
            let mut step = run.workflow.steps[run.current_step].clone();
            self.edit(|state| {
                let current = state.runs.get_mut(id).unwrap();
                if current
                    .account_progress
                    .as_ref()
                    .is_none_or(|p| p.step_id != step.id)
                {
                    current.account_progress = Some(AccountProgress {
                        step_id: step.id.clone(),
                        selected_account_id: step.account_id.clone(),
                        attempted_account_ids: vec![],
                        exhausted_account_ids: vec![],
                        pending_account_id: None,
                        pending_reason: None,
                        requires_approval: false,
                        read_only_baseline: None,
                    });
                }
                Ok(())
            })?;
            run = self.get(id)?;
            let progress = run.account_progress.as_ref().unwrap();
            if progress
                .exhausted_account_ids
                .contains(&progress.selected_account_id)
            {
                return self.account_required(id, None, "Selected account reached its limit. Explicitly retry after reset or select a configured fallback.");
            }
            step.account_id = progress.selected_account_id.clone();
            if !progress.exhausted_account_ids.is_empty() {
                step.instructions.push_str("\nA previous account reached its quota during this role. The same isolated copy may contain partial work. Inspect it and continue the task without assuming the previous attempt completed.");
            }
            self.edit(|state| {
                let run = state.runs.get_mut(id).unwrap();
                let progress = run.account_progress.as_mut().unwrap();
                if !progress.attempted_account_ids.contains(&step.account_id) {
                    progress.attempted_account_ids.push(step.account_id.clone());
                }
                run.state = RunState::Running;
                run.error = None;
                if step.write {
                    run.review_hash = None;
                }
                event(run, "stepStarted", &step.name);
                Ok(())
            })?;
            run = self.get(id)?;
            let before = if step.write {
                None
            } else {
                let hash = runtime.hash(&run)?;
                self.edit(|state| {
                    let p = state
                        .runs
                        .get_mut(id)
                        .unwrap()
                        .account_progress
                        .as_mut()
                        .unwrap();
                    if p.read_only_baseline.get_or_insert_with(|| hash.clone()) != &hash {
                        return Err(
                            "Read-only files changed since this role began. Start a new run."
                                .into(),
                        );
                    }
                    Ok(())
                })?;
                Some(hash)
            };
            let engine = self.clone();
            let owned = id.to_owned();
            let last_progress =
                Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
            let emit = move |value: Event| {
                if value.kind == "progress" {
                    let mut last = last_progress.lock().unwrap();
                    if last.elapsed() < std::time::Duration::from_millis(250) {
                        return;
                    }
                    *last = std::time::Instant::now();
                }
                let _ = engine.edit(|state| {
                    let run = state.runs.get_mut(&owned).ok_or("Run not found.")?;
                    event(run, &value.kind, &value.message);
                    Ok(())
                });
            };
            let output = match runtime.execute_checked(&run, &step, control.cancel.clone(), &emit) {
                Ok(output) => output,
                Err(failure) => {
                    // A failed writer may leave valid partial work, but snapshot/binding errors
                    // must still fail before offering account selection.
                    let after_failure = runtime.hash(&run).map_err(|e| {
                        format!(
                            "{} Isolated files could not be verified: {}",
                            failure.message, e
                        )
                    })?;
                    if let Some(before) = &before {
                        if after_failure != *before {
                            return Err("A read-only role changed isolated files before failing; account switching is blocked.".into());
                        }
                    }
                    if failure.kind != FailureKind::Quota {
                        if control.cancel.load(Ordering::Acquire) {
                            return self.finish(
                                id,
                                RunState::Cancelled,
                                "Cancelled after provider failure; isolated work retained.",
                            );
                        }
                        if control.pause.load(Ordering::Acquire) {
                            return self.finish(
                                id,
                                RunState::Paused,
                                "Paused after provider failure; isolated work retained.",
                            );
                        }
                        return self.account_required(id,None,&format!("Provider execution failed. Retry or select a configured account explicitly; no automatic switch occurred. {}",failure.message));
                    }
                    self.edit(|state| {
                        let current = state.runs.get_mut(id).unwrap();
                        let progress = current.account_progress.as_mut().unwrap();
                        if !progress.exhausted_account_ids.contains(&step.account_id) {
                            progress.exhausted_account_ids.push(step.account_id.clone());
                        }
                        event(
                            current,
                            "accountQuota",
                            &format!(
                                "Account {} reached its limit: {}",
                                step.account_id,
                                bounded(&failure.message, 2048)
                            ),
                        );
                        Ok(())
                    })?;
                    if control.cancel.load(Ordering::Acquire) {
                        return self.finish(
                            id,
                            RunState::Cancelled,
                            "Cancelled after quota failure; isolated work retained.",
                        );
                    }
                    if control.pause.load(Ordering::Acquire) {
                        return self.finish(
                            id,
                            RunState::Paused,
                            "Paused after quota failure; isolated work retained.",
                        );
                    }
                    let current = self.get(id)?;
                    let progress = current.account_progress.as_ref().unwrap();
                    let next = current.workflow.steps[current.current_step]
                        .fallback_account_ids
                        .iter()
                        .find(|id| {
                            !progress.attempted_account_ids.contains(id)
                                && !progress.exhausted_account_ids.contains(id)
                        })
                        .cloned();
                    let Some(next) = next else {
                        return self.account_required(id,None,"All selected accounts reached their limits. Retry explicitly after an account resets.");
                    };
                    let status = runtime
                        .fallback_subscription(&current, &next, control.cancel.clone())
                        .unwrap_or_else(SubscriptionStatus::RequiresApproval);
                    if control.cancel.load(Ordering::Acquire) {
                        return self.finish(
                            id,
                            RunState::Cancelled,
                            "Cancelled before account switch.",
                        );
                    }
                    if control.pause.load(Ordering::Acquire) {
                        return self.finish(id, RunState::Paused, "Paused before account switch.");
                    }
                    match status {
                        SubscriptionStatus::VerifiedSubscription => {
                            self.select_account(id,&next,"Automatically selected the next verified subscription account after a quota error.")?;
                            continue;
                        }
                        SubscriptionStatus::RequiresApproval(reason) => {
                            return self.account_required(id, Some(next), &reason)
                        }
                    }
                }
            };
            if control.cancel.load(Ordering::Acquire) {
                return self.finish(
                    id,
                    RunState::Cancelled,
                    "Run cancelled after its process stopped.",
                );
            }
            if output.text.len() > 1024 * 1024 || output.step_id != step.id {
                return Err("Step returned invalid or oversized public output.".into());
            }
            self.edit(|state| {
                let run = state.runs.get_mut(id).unwrap();
                run.outputs.retain(|o| o.step_id != step.id);
                run.outputs.push(output.clone());
                Ok(())
            })?;
            let reviewed = if let Some(before) = before {
                let after = runtime.hash(&run)?;
                if before != after {
                    return Err(
                        "A read-only review changed the isolated files. Nothing can be approved."
                            .into(),
                    );
                }
                if output.review_passed != Some(true) {
                    let changes = runtime.changes(&run)?;
                    let omissions = runtime.review_omissions(&run)?;
                    if serde_json::to_vec(&changes)
                        .map_err(|_| "Cannot encode changes")?
                        .len()
                        > CHANGES_LIMIT
                    {
                        return Err("Changes exceed review limit".into());
                    }
                    return self.edit(|state|{let current=state.runs.get_mut(id).unwrap();current.state=RunState::ReviewFailed;current.review_hash=Some(after);current.changes=changes;current.omissions=omissions;current.error=Some("Reviewer reported findings. Choose whether to send them back or inspect changes for human approval.".into());event(current,"reviewFailed","Review advice did not pass. No retry or application was started.");state.active=None;Ok(())});
                }
                Some(after)
            } else {
                None
            };
            self.edit(|state| {
                let run = state.runs.get_mut(id).unwrap();
                run.outputs.retain(|o| o.step_id != step.id);
                run.outputs.push(output);
                run.current_step += 1;
                run.account_progress = None;
                if let Some(hash) = reviewed {
                    run.review_hash = Some(hash);
                }
                event(run, "stepCompleted", &step.name);
                Ok(())
            })?;
        }
    }
    fn finish(&self, id: &str, status: RunState, message: &str) -> Result<(), String> {
        self.edit(|state| {
            let run = state.runs.get_mut(id).ok_or("Run not found.")?;
            run.state = status;
            if run.state == RunState::Cancelled {
                run.review_hash = None;
            }
            event(run, "state", message);
            state.active = None;
            Ok(())
        })
    }
    pub fn pause(&self, id: &str) -> Result<(), String> {
        self.edit(|state| {
            let control = state
                .active
                .as_ref()
                .filter(|c| c.id == id)
                .ok_or("This run is not active.")?;
            let run = state.runs.get_mut(id).unwrap();
            if matches!(
                run.state,
                RunState::Applying | RunState::Recovering | RunState::Deleting
            ) {
                return Err("Application is already in progress.".into());
            }
            control.pause.store(true, Ordering::Release);
            run.state = RunState::Pausing;
            event(
                run,
                "pauseRequested",
                "Pause requested; the current process will finish first.",
            );
            Ok(())
        })
    }
    /// App shutdown/page cleanup: stop executing providers without discarding review or pause state.
    pub fn stop_active(&self) -> Result<(), String> {
        self.edit(|state|{
            let Some(control)=state.active.as_ref() else{return Ok(());};
            let Some(run)=state.runs.get_mut(&control.id) else{return Err("Active run not found".into());};
            if matches!(run.state,RunState::Preparing|RunState::Running|RunState::Pausing|RunState::Cancelling){
                control.cancel.store(true,Ordering::Release);run.state=RunState::Cancelling;event(run,"stopRequested","App cleanup requested provider cancellation. Saved review and paused runs are unchanged.");
            }
            Ok(())
        })
    }
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        self.edit(|state| {
            let run = state.runs.get_mut(id).ok_or("Run not found.")?;
            if matches!(
                run.state,
                RunState::Applying
                    | RunState::Recovering
                    | RunState::RecoveryRequired
                    | RunState::Deleting
                    | RunState::DeletionIncomplete
                    | RunState::Applied
                    | RunState::Rejected
            ) {
                return Err("An approved application cannot be cancelled here.".into());
            }
            if let Some(control) = state.active.as_ref().filter(|c| c.id == id) {
                control.cancel.store(true, Ordering::Release);
                run.state = RunState::Cancelling;
            } else {
                run.state = RunState::Cancelled;
                run.review_hash = None;
            }
            event(
                run,
                "cancelRequested",
                "Cancellation requested. Active processes must stop before completion.",
            );
            Ok(())
        })
    }
    fn account_required(
        &self,
        id: &str,
        candidate: Option<String>,
        reason: &str,
    ) -> Result<(), String> {
        self.edit(|state| {
            let run = state.runs.get_mut(id).ok_or("Run not found")?;
            let progress = run
                .account_progress
                .as_mut()
                .ok_or("Missing account progress")?;
            progress.requires_approval = candidate.is_some();
            progress.pending_account_id = candidate;
            progress.pending_reason = Some(bounded(reason, 4096));
            run.state = match run.state {
                RunState::Cancelling => RunState::Cancelled,
                RunState::Pausing => RunState::Paused,
                _ => RunState::AccountRequired,
            };
            run.error = Some(bounded(reason, 4096));
            event(run, "accountRequired", reason);
            state.active = None;
            Ok(())
        })
    }
    fn select_account(&self, id: &str, candidate: &str, message: &str) -> Result<(), String> {
        self.edit(|state| {
            let run = state.runs.get_mut(id).ok_or("Run not found")?;
            let p = run
                .account_progress
                .as_mut()
                .ok_or("Missing account progress")?;
            p.selected_account_id = candidate.into();
            p.pending_account_id = None;
            p.pending_reason = None;
            p.requires_approval = false;
            event(
                run,
                "accountSwitched",
                &format!("{} Account: {}", message, candidate),
            );
            Ok(())
        })
    }
    /// Explicit selection/retry from the frozen account pool. Paid or unverifiable fallback needs consent.
    pub fn use_fallback(
        &self,
        id: &str,
        candidate: &str,
        allow_paid: bool,
        runtime: Arc<dyn Runtime>,
    ) -> Result<Run, String> {
        let run = self.get(id)?;
        if run.state != RunState::AccountRequired {
            return Err("This run is not waiting for an account decision".into());
        }
        let step = run
            .workflow
            .steps
            .get(run.current_step)
            .ok_or("No current role")?;
        if candidate != step.account_id
            && !step.fallback_account_ids.iter().any(|id| id == candidate)
        {
            return Err("Account was not selected before this run started".into());
        }
        if runtime.preflight(&spec(&run))? != run.runtime_fingerprint {
            return Err("Selected account configuration changed; start a new run".into());
        }
        let control = Arc::new(Control {
            id: id.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        let status = runtime
            .fallback_subscription(&run, candidate, control.cancel.clone())
            .unwrap_or_else(SubscriptionStatus::RequiresApproval);
        if let SubscriptionStatus::RequiresApproval(reason) = status {
            if !allow_paid {
                return Err(format!(
                    "Explicit paid/API billing approval required: {}",
                    reason
                ));
            }
        }
        self.edit(|state| {
            if state.active.is_some() {
                return Err("Another workflow is active".into());
            }
            let current = state.runs.get_mut(id).ok_or("Run not found")?;
            if current.state != RunState::AccountRequired
                || current.current_step != run.current_step
            {
                return Err("Run state changed".into());
            }
            let p = current
                .account_progress
                .as_mut()
                .ok_or("Missing account progress")?;
            p.selected_account_id = candidate.into();
            p.pending_account_id = None;
            p.pending_reason = None;
            p.requires_approval = false;
            p.exhausted_account_ids.retain(|id| id != candidate);
            current.state = RunState::Preparing;
            current.error = None;
            event(
                current,
                "accountConfirmed",
                &format!(
                    "Human selected account {}{}",
                    candidate,
                    if allow_paid {
                        " with explicit paid/API billing consent"
                    } else {
                        " (verified subscription)"
                    }
                ),
            );
            state.active = Some(control.clone());
            Ok(())
        })?;
        self.launch(id.into(), control, runtime);
        self.get(id)
    }
    pub fn resume(&self, id: &str, runtime: Arc<dyn Runtime>) -> Result<Run, String> {
        let run = self.get(id)?;
        if !matches!(
            run.state,
            RunState::Paused | RunState::Interrupted | RunState::Failed | RunState::Cancelled
        ) {
            return Err("This run cannot be resumed.".into());
        }
        if runtime.preflight(&spec(&run))? != run.runtime_fingerprint {
            return Err(
                "Account configuration or credentials changed. Start a new run after preflight."
                    .into(),
            );
        }
        let control = Arc::new(Control {
            id: id.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        let launch = self.edit(|state| {
            if state.active.is_some() {
                return Err("Another workflow is active.".into());
            }
            let current = state.runs.get_mut(id).unwrap();
            if current.state != run.state {
                return Err("Run state changed.".into());
            }
            if current.current_step == current.workflow.steps.len() && current.review_hash.is_none()
            {
                current.current_step = current.workflow.steps.len() - 1;
            }
            if let Some(p) = current.account_progress.as_mut() {
                if current
                    .workflow
                    .steps
                    .get(current.current_step)
                    .is_some_and(|step| step.account_id != p.selected_account_id)
                {
                    p.pending_reason =
                        Some("Confirm this backup again before resuming the role.".into());
                    p.pending_account_id = Some(p.selected_account_id.clone());
                    p.requires_approval = true;
                    current.state = RunState::AccountRequired;
                    return Ok(false);
                }
            }
            current.state = RunState::Preparing;
            current.error = None;
            event(
                current,
                "resumed",
                "Run resumed manually with the existing isolated copy.",
            );
            state.active = Some(control.clone());
            Ok(true)
        })?;
        if !launch {
            return self.get(id);
        }
        self.launch(id.into(), control, runtime);
        self.get(id)
    }
    /// Explicit user action: recovery may roll back writes in the original workspace.
    pub fn recover(&self, id: &str, runtime: Arc<dyn Runtime>) -> Result<RecoveryReport, String> {
        let run = self.get(id)?;
        if run.state != RunState::RecoveryRequired {
            return Err("This run does not require apply recovery".into());
        }
        let control = Arc::new(Control {
            id: id.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        self.edit(|state| {
            if state.active.is_some() {
                return Err("Another workflow is active".into());
            }
            let current = state.runs.get_mut(id).ok_or("Run not found")?;
            if current.state != RunState::RecoveryRequired {
                return Err("Run state changed".into());
            }
            current.state = RunState::Recovering;
            event(
                current,
                "recovering",
                "Human requested apply recovery; original files may be restored.",
            );
            state.active = Some(control);
            Ok(())
        })?;
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.recover(&run)))
                .unwrap_or_else(|_| Err("Recovery runtime stopped unexpectedly".into()));
        match outcome {
            Ok(report) => {
                let known = matches!(
                    report.status.as_str(),
                    "none" | "rolledBack" | "committed" | "conflicts"
                );
                let conflict =
                    report.status == "conflicts" || !report.conflicts.is_empty() || !known;
                self.edit(|state|{
                    let current=state.runs.get_mut(id).unwrap();current.review_hash=None;current.apply_receipt=Some(report.receipt.clone());current.recovery_conflicts=report.conflicts.clone();current.warnings=report.warnings.clone();
                    if conflict{current.state=RunState::RecoveryRequired;current.error=Some("Apply recovery has unresolved conflicts; inspect receipt before retrying".into());}
                    else if report.status=="committed"{current.state=RunState::Applied;current.error=None;}
                    else{current.state=RunState::Interrupted;current.error=None;current.current_step=current.workflow.steps.len().saturating_sub(1);let review=current.workflow.steps.last().map(|s|s.id.clone());current.outputs.retain(|o|Some(&o.step_id)!=review.as_ref());current.changes.clear();}
                    event(current,"recovery",&format!("Apply recovery: {}; {} restored, {} conflicts",report.status,report.restored.len(),report.conflicts.len()));for warning in &report.warnings{event(current,"recoveryWarning",warning);}state.active=None;Ok(())
                })?;
                if conflict {
                    Err(
                        "Apply recovery has unresolved conflicts; inspect receipt before retrying"
                            .into(),
                    )
                } else {
                    Ok(report)
                }
            }
            Err(error) => {
                self.edit(|state| {
                    let current = state.runs.get_mut(id).unwrap();
                    current.state = RunState::RecoveryRequired;
                    current.review_hash = None;
                    current.error = Some(bounded(&error, 4096));
                    event(current, "recoveryFailed", &error);
                    state.active = None;
                    Ok(())
                })?;
                Err(bounded(&error, 4096))
            }
        }
    }
    pub fn approve(
        &self,
        id: &str,
        hash: &str,
        runtime: Arc<dyn Runtime>,
    ) -> Result<ApplyReport, String> {
        let run = self.get(id)?;
        if run.state != RunState::AwaitingApproval || run.review_hash.as_deref() != Some(hash) {
            return Err("This exact reviewed change set is not awaiting approval.".into());
        }
        let warnings = match runtime.preflight_apply(&run, hash) {
            Ok(warnings) => warnings,
            Err(error) => {
                self.edit(|state| {
                    let current = state.runs.get_mut(id).ok_or("Run not found")?;
                    if current.state != RunState::AwaitingApproval
                        || current.review_hash.as_deref() != Some(hash)
                    {
                        return Err("Approval state changed".into());
                    }
                    current.error = Some(bounded(&error, 4096));
                    event(current, "applyPreflightFailed", &error);
                    Ok(())
                })?;
                return Err(bounded(&error, 4096));
            }
        };
        let control = Arc::new(Control {
            id: id.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        self.edit(|state| {
            if state.active.is_some() {
                return Err("Another workflow is active.".into());
            }
            let current = state.runs.get_mut(id).unwrap();
            if current.state != RunState::AwaitingApproval
                || current.review_hash.as_deref() != Some(hash)
            {
                return Err("Approval state changed.".into());
            }
            current.warnings = warnings.clone();
            for warning in &warnings {
                event(current, "applyPreflightWarning", warning);
            }
            current.state = RunState::Applying;
            event(
                current,
                "approved",
                "Human approved this exact reviewed hash.",
            );
            state.active = Some(control);
            Ok(())
        })?;
        let mut attempted = false;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if runtime.hash(&run).map_err(|message|ApplyFailure{message,phase:ApplyPhase::Unknown})? != hash {
                return Err(ApplyFailure{message:"Files changed after review. Nothing was applied.".into(),phase:ApplyPhase::Unknown});
            }
            attempted=true;runtime.apply_checked(&run, hash)
        })).unwrap_or_else(|_|Err(ApplyFailure{message:"Application runtime stopped unexpectedly; inspect the apply receipt before retrying.".into(),phase:ApplyPhase::Unknown}));
        match result {
            Ok(report) => {
                self.edit(|state| {
                    let run = state.runs.get_mut(id).unwrap();
                    run.state = RunState::Applied;
                    run.apply_receipt = Some(report.receipt.clone());
                    for warning in &report.warnings {
                        run.warnings.push(warning.clone());
                        event(run, "applyWarning", warning);
                    }
                    event(
                        run,
                        "applied",
                        "Approved changes applied to the original workspace.",
                    );
                    state.active = None;
                    Ok(())
                })?;
                Ok(report)
            }
            Err(error) => {
                let preserved = error.phase == ApplyPhase::Refused
                    || (error.phase == ApplyPhase::RolledBack
                        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            runtime.hash(&run)
                        }))
                        .ok()
                        .and_then(Result::ok)
                        .as_deref()
                            == Some(hash));
                self.edit(|state| {
                    let run = state.runs.get_mut(id).unwrap();
                    run.state = if preserved {
                        RunState::AwaitingApproval
                    } else if attempted {
                        RunState::RecoveryRequired
                    } else {
                        RunState::Failed
                    };
                    run.error = Some(bounded(&error.message, 4096));
                    if !preserved {
                        run.review_hash = None;
                    }
                    event(
                        run,
                        if preserved {
                            "applyRefused"
                        } else {
                            "applyFailed"
                        },
                        &error.message,
                    );
                    state.active = None;
                    Ok(())
                })?;
                Err(bounded(&error.message, 4096))
            }
        }
    }
    pub fn send_findings_back(&self, id: &str, runtime: Arc<dyn Runtime>) -> Result<Run, String> {
        let run = self.get(id)?;
        if run.state != RunState::ReviewFailed {
            return Err("This run has no pending review findings".into());
        }
        if run.review_round >= 2 {
            return Err("Two revision rounds have been used. Inspect the changes or start a new task explicitly.".into());
        }
        if runtime.preflight(&spec(&run))? != run.runtime_fingerprint {
            return Err("Account configuration changed; start a new run".into());
        }
        let implementer = run.workflow.steps[..run.current_step]
            .iter()
            .rposition(|step| step.write)
            .ok_or("No preceding implementer can receive findings")?;
        let control = Arc::new(Control {
            id: id.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        self.edit(|state|{if state.active.is_some(){return Err("Another workflow is active".into());}let current=state.runs.get_mut(id).unwrap();if current.state!=RunState::ReviewFailed||current.review_round!=run.review_round{return Err("Run state changed".into());}current.review_round+=1;current.current_step=implementer;current.account_progress=None;current.state=RunState::Preparing;current.review_hash=None;current.error=None;event(current,"findingsReturned","Human requested another implementation/review round. Previous findings remain in step outputs.");state.active=Some(control.clone());Ok(())})?;
        self.launch(id.into(), control, runtime);
        self.get(id)
    }
    /// Explicit paid continuation; a failed intermediate read-only role is advisory.
    pub fn continue_after_findings(
        &self,
        id: &str,
        runtime: Arc<dyn Runtime>,
    ) -> Result<Run, String> {
        let run = self.get(id)?;
        if run.state != RunState::ReviewFailed || run.current_step + 1 >= run.workflow.steps.len() {
            return Err("Only intermediate review findings can be continued".into());
        }
        self.restart_review_action(run, runtime, false)
    }
    /// Explicit paid re-review of the current isolated copy; never starts automatically.
    pub fn review_again(&self, id: &str, runtime: Arc<dyn Runtime>) -> Result<Run, String> {
        let run = self.get(id)?;
        if !matches!(
            run.state,
            RunState::AwaitingApproval | RunState::ReviewFailed
        ) {
            return Err("This run is not awaiting a review decision".into());
        }
        self.restart_review_action(run, runtime, true)
    }
    fn restart_review_action(
        &self,
        run: Run,
        runtime: Arc<dyn Runtime>,
        review_again: bool,
    ) -> Result<Run, String> {
        if runtime.preflight(&spec(&run))? != run.runtime_fingerprint {
            return Err("Account configuration changed; start a new run".into());
        }
        let next = if review_again {
            run.current_step.min(run.workflow.steps.len() - 1)
        } else {
            run.current_step + 1
        };
        if review_again && run.workflow.steps[next].write {
            return Err("A read-only review step is required".into());
        }
        let control = Arc::new(Control {
            id: run.id.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        self.edit(|state| {
            if state.active.is_some() { return Err("Another workflow is active".into()); }
            let current = state.runs.get_mut(&run.id).ok_or("Run not found")?;
            if current.state != run.state || current.current_step != run.current_step || current.review_hash != run.review_hash { return Err("Run state changed".into()); }
            current.current_step = next;
            current.account_progress = None;
            current.state = RunState::Preparing;
            current.review_hash = None;
            current.error = None;
            event(current, if review_again {"reviewRequested"} else {"intermediateOverride"}, if review_again {"Human explicitly requested another paid review of the isolated copy."} else {"Human continued past intermediate findings. Findings remain in outputs; later roles will execute and final approval is still required."});
            state.active = Some(control.clone());
            Ok(())
        })?;
        self.launch(run.id.clone(), control, runtime);
        self.get(&run.id)
    }
    pub fn review_anyway(&self, id: &str) -> Result<Run, String> {
        self.edit(|state|{if state.active.is_some(){return Err("Another workflow is active".into());}let run=state.runs.get_mut(id).ok_or("Run not found")?;if run.state!=RunState::ReviewFailed||run.review_hash.is_none(){return Err("No failed review is available".into());}if run.current_step+1!=run.workflow.steps.len(){return Err("Only a final review can be advanced to human approval".into());}run.state=RunState::AwaitingApproval;event(run,"reviewOverride","Human chose to inspect changes despite reviewer findings. Review did not pass; exact-hash approval is still required.");Ok(run.clone())})
    }
    pub fn delete(&self, id: &str, runtime: Arc<dyn Runtime>) -> Result<(), String> {
        let run = self.get(id)?;
        let control = Arc::new(Control {
            id: id.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            pause: AtomicBool::new(false),
        });
        self.edit(|state| {
            if state.active.is_some() {
                return Err("Another workflow is active".into());
            }
            let current = state.runs.get_mut(id).ok_or("Run not found")?;
            if active_state(&current.state) || current.state == RunState::RecoveryRequired {
                return Err("Recover or stop this run before deleting it".into());
            }
            if current.state != run.state {
                return Err("Run state changed".into());
            }
            current.state = RunState::Deleting;
            state.active = Some(control);
            Ok(())
        })?;
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.delete_run(&run)))
                .unwrap_or_else(|_| Err("Run deletion stopped unexpectedly".into()));
        match result {
            Ok(()) => self.edit(|state| {
                state.runs.remove(id);
                state.active = None;
                Ok(())
            }),
            Err(error) => {
                self.edit(|state| {
                    let current = state.runs.get_mut(id).unwrap();
                    current.state = RunState::DeletionIncomplete;
                    current.error = Some(bounded(&error, 4096));
                    state.active = None;
                    Ok(())
                })?;
                Err(bounded(&error, 4096))
            }
        }
    }
    pub fn reject(&self, id: &str) -> Result<(), String> {
        self.edit(|state| {
            if state.active.as_ref().is_some_and(|c| c.id == id) {
                return Err("Cancel the active run before rejecting it.".into());
            }
            let run = state.runs.get_mut(id).ok_or("Run not found.")?;
            if matches!(
                run.state,
                RunState::Applied
                    | RunState::RecoveryRequired
                    | RunState::Recovering
                    | RunState::DeletionIncomplete
                    | RunState::Deleting
            ) {
                return Err("Changes were already applied.".into());
            }
            run.state = RunState::Rejected;
            run.review_hash = None;
            event(
                run,
                "rejected",
                "Changes rejected; the isolated copy was retained.",
            );
            Ok(())
        })
    }
}
fn regular(path: &Path, directory: bool) -> Result<(), String> {
    let m = fs::symlink_metadata(path).map_err(|_| "Cannot inspect workflow path.")?;
    if m.file_type().is_symlink() || m.is_dir() != directory {
        return Err("Workflow storage must use regular paths.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err("Workflow storage cannot use reparse points.".into());
        }
    }
    Ok(())
}
fn atomic_write(directory: &Path, data: &[u8]) -> Result<(), String> {
    regular(directory, true)?;
    let target = directory.join("runs.json");
    if fs::symlink_metadata(&target).is_ok() {
        regular(&target, false)?;
    }
    let temp = directory.join(format!(
        ".runs-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options
            .open(&temp)
            .map_err(|_| "Cannot stage workflow state.")?;
        file.write_all(data)
            .and_then(|_| file.sync_all())
            .map_err(|_| "Cannot flush workflow state.")?;
        drop(file);
        #[cfg(not(windows))]
        fs::rename(&temp, &target).map_err(|_| "Cannot replace workflow state.")?;
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            };
            let source: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
            let destination: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
            if unsafe {
                MoveFileExW(
                    source.as_ptr(),
                    destination.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err("Cannot replace workflow state.".into());
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    struct Fake {
        hash: Mutex<String>,
        block: AtomicBool,
        started: AtomicBool,
        applies: AtomicU64,
        review: bool,
        apply_conflict: AtomicBool,
        credentials_unavailable: AtomicBool,
        refusal: AtomicBool,
        deletions: AtomicU64,
        saw_findings: AtomicBool,
        recovery_status: Mutex<String>,
    }
    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                hash: Mutex::new("content-v1".into()),
                block: AtomicBool::new(false),
                started: AtomicBool::new(false),
                applies: AtomicU64::new(0),
                review: true,
                apply_conflict: AtomicBool::new(false),
                credentials_unavailable: AtomicBool::new(false),
                refusal: AtomicBool::new(false),
                deletions: AtomicU64::new(0),
                saw_findings: AtomicBool::new(false),
                recovery_status: Mutex::new("none".into()),
            })
        }
    }
    impl Runtime for Fake {
        fn preflight(&self, _: &StartSpec) -> Result<String, String> {
            if self.credentials_unavailable.load(Ordering::Acquire) {
                return Err("Account removed".into());
            }
            Ok("accounts-revision-1".into())
        }
        fn prepare(&self, _: &Run, _: Arc<AtomicBool>) -> Result<Snapshot, String> {
            Ok(Snapshot {
                source: "/original".into(),
                isolated: "/copy".into(),
                directory: "/run".into(),
                baseline: BTreeMap::new(),
                omissions: Vec::new(),
            })
        }
        fn execute(
            &self,
            run: &Run,
            step: &Step,
            _: Arc<AtomicBool>,
            emit: &(dyn Fn(Event) + Send + Sync),
        ) -> Result<StepOutput, String> {
            if step.write
                && run.review_round > 0
                && run.outputs.iter().any(|o| o.review_passed == Some(false))
            {
                self.saw_findings.store(true, Ordering::Release);
            }
            self.started.store(true, Ordering::Release);
            while self.block.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
            emit(Event {
                kind: "progress".into(),
                message: "Public progress".into(),
            });
            Ok(StepOutput {
                step_id: step.id.clone(),
                text: "Public output".into(),
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: None,
                review_passed: if step.write { None } else { Some(self.review) },
            })
        }
        fn changes(&self, _: &Run) -> Result<Vec<Change>, String> {
            Ok(vec![])
        }
        fn hash(&self, _: &Run) -> Result<String, String> {
            Ok(self.hash.lock().unwrap().clone())
        }
        fn preflight_apply(&self, _: &Run, _: &str) -> Result<Vec<String>, String> {
            if self.apply_conflict.load(Ordering::Acquire) {
                Err("Original changed".into())
            } else {
                Ok(vec!["Fixture preflight warning".into()])
            }
        }
        fn review_omissions(&self, _: &Run) -> Result<Vec<Omission>, String> {
            Ok(vec![Omission {
                path: "build/generated.js".into(),
                reason: "generated".into(),
            }])
        }
        fn delete_run(&self, _: &Run) -> Result<(), String> {
            self.deletions.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn recover(&self, _: &Run) -> Result<RecoveryReport, String> {
            let status = self.recovery_status.lock().unwrap().clone();
            if status == "panic" {
                panic!("fixture recovery crash");
            }
            Ok(RecoveryReport {
                conflicts: if status == "conflicts" {
                    vec!["a.txt".into()]
                } else {
                    vec![]
                },
                restored: vec![],
                status,
                receipt: "/fixture-receipt".into(),
                warnings: vec![],
            })
        }
        fn apply_checked(&self, run: &Run, expected: &str) -> Result<ApplyReport, ApplyFailure> {
            let status = self.recovery_status.lock().unwrap().clone();
            if status == "apply-panic" {
                panic!("fixture apply panic");
            }
            if status == "apply-rolled-back" || status == "apply-rolled-back-changed" {
                if status.ends_with("-changed") {
                    *self.hash.lock().unwrap() = "changed-after-rollback".into();
                }
                return Err(ApplyFailure {
                    message: "Fully rolled back".into(),
                    phase: ApplyPhase::RolledBack,
                });
            }
            if status == "apply-unknown" {
                return Err(ApplyFailure {
                    message: "No hardlink staging available".into(),
                    phase: ApplyPhase::Unknown,
                });
            }
            if self.refusal.load(Ordering::Acquire) {
                Err(ApplyFailure {
                    message: "No hardlink staging available".into(),
                    phase: ApplyPhase::Refused,
                })
            } else {
                self.apply(run, expected).map_err(|message| ApplyFailure {
                    message,
                    phase: ApplyPhase::Unknown,
                })
            }
        }
        fn apply(&self, _: &Run, expected: &str) -> Result<ApplyReport, String> {
            if &*self.hash.lock().unwrap() != expected {
                return Err("Conflict".into());
            }
            self.applies.fetch_add(1, Ordering::SeqCst);
            Ok(ApplyReport {
                changed: 1,
                warnings: vec!["Another program version was kept".into()],
                receipt: "/receipt".into(),
            })
        }
    }
    fn fixture() -> (Engine, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "ax-engine-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        (Engine::open(&dir).unwrap(), dir)
    }
    fn input() -> StartSpec {
        StartSpec {
            workspace: "/original".into(),
            task: "implement a fixture".into(),
            workflow: Workflow {
                id: "implement-review".into(),
                name: "Implement and review".into(),
                steps: vec![
                    Step {
                        id: "implement".into(),
                        name: "Implement".into(),
                        account_id: "a".into(),
                        fallback_account_ids: vec![],
                        instructions: String::new(),
                        write: true,
                        timeout_seconds: 5,
                        max_turns: 4,
                        max_output_tokens: 1000,
                    },
                    Step {
                        id: "review".into(),
                        name: "Review".into(),
                        account_id: "b".into(),
                        fallback_account_ids: vec![],
                        instructions: String::new(),
                        write: false,
                        timeout_seconds: 5,
                        max_turns: 4,
                        max_output_tokens: 1000,
                    },
                ],
            },
        }
    }
    fn wait(engine: &Engine, id: &str, state: RunState) -> Run {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let run = engine.get(id).unwrap();
            if run.state == state {
                return run;
            }
            assert!(
                Instant::now() < until,
                "state {:?}, wanted {:?}: {:?}",
                run.state,
                state,
                run.error
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn interrupted_apply(state: RunState) -> (Engine, PathBuf, Arc<Fake>, String) {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        e.edit(|s| {
            s.runs.get_mut(&run.id).unwrap().state = state;
            Ok(())
        })
        .unwrap();
        drop(e);
        (Engine::open(&dir).unwrap(), dir, rt, run.id)
    }
    #[test]
    fn interrupted_apply_requires_explicit_recovery_and_committed_never_reapplies() {
        let (e, dir, rt, id) = interrupted_apply(RunState::Applying);
        assert_eq!(e.get(&id).unwrap().state, RunState::RecoveryRequired);
        assert!(e.resume(&id, rt.clone()).is_err());
        assert!(e.cancel(&id).is_err());
        assert!(e.reject(&id).is_err());
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        *rt.recovery_status.lock().unwrap() = "committed".into();
        assert_eq!(e.recover(&id, rt.clone()).unwrap().status, "committed");
        assert_eq!(e.get(&id).unwrap().state, RunState::Applied);
        assert!(e.resume(&id, rt.clone()).is_err());
        assert!(e.approve(&id, "content-v1", rt.clone()).is_err());
        assert!(e.recover(&id, rt).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn rollback_and_no_receipt_require_fresh_final_review() {
        for status in ["rolledBack", "none"] {
            let (e, dir, rt, id) = interrupted_apply(RunState::Applying);
            *rt.recovery_status.lock().unwrap() = status.into();
            e.recover(&id, rt.clone()).unwrap();
            let run = e.get(&id).unwrap();
            assert_eq!(run.state, RunState::Interrupted);
            assert_eq!(run.current_step, run.workflow.steps.len() - 1);
            assert!(run.review_hash.is_none());
            assert!(!run.outputs.iter().any(|o| o.step_id == "review"));
            e.resume(&id, rt).unwrap();
            wait(&e, &id, RunState::AwaitingApproval);
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn conflicts_and_recovery_crash_remain_recovery_required() {
        for status in ["conflicts", "panic"] {
            let (e, dir, rt, id) = interrupted_apply(RunState::Recovering);
            *rt.recovery_status.lock().unwrap() = status.into();
            assert!(e.recover(&id, rt.clone()).is_err());
            assert_eq!(e.get(&id).unwrap().state, RunState::RecoveryRequired);
            assert!(e.resume(&id, rt).is_err());
            assert!(e.0.state.lock().unwrap().active.is_none());
            drop(e);
            assert_eq!(
                Engine::open(&dir).unwrap().get(&id).unwrap().state,
                RunState::RecoveryRequired
            );
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn human_approval_is_required_and_hash_conflicts_refuse_apply() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        assert!(e.approve(&run.id, "unreviewed", rt.clone()).is_err());
        let run = wait(&e, &run.id, RunState::AwaitingApproval);
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        *rt.hash.lock().unwrap() = "modified-after-review".into();
        assert!(e
            .approve(&run.id, run.review_hash.as_ref().unwrap(), rt.clone())
            .is_err());
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn successful_review_can_be_approved_once() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        let run = wait(&e, &run.id, RunState::AwaitingApproval);
        let hash = run.review_hash.unwrap();
        e.approve(&run.id, &hash, rt.clone()).unwrap();
        assert_eq!(e.get(&run.id).unwrap().state, RunState::Applied);
        assert!(e.approve(&run.id, &hash, rt.clone()).is_err());
        assert_eq!(rt.applies.load(Ordering::SeqCst), 1);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn cancel_is_not_sealed_until_execution_returns() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        rt.block.store(true, Ordering::Release);
        let run = e.start(input(), rt.clone()).unwrap();
        while !rt.started.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        e.cancel(&run.id).unwrap();
        assert_eq!(e.get(&run.id).unwrap().state, RunState::Cancelling);
        assert!(e.start(input(), rt.clone()).is_err());
        rt.block.store(false, Ordering::Release);
        wait(&e, &run.id, RunState::Cancelled);
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn pause_waits_for_step_and_resume_continues_manually() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        rt.block.store(true, Ordering::Release);
        let run = e.start(input(), rt.clone()).unwrap();
        while !rt.started.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        e.pause(&run.id).unwrap();
        assert_eq!(e.get(&run.id).unwrap().state, RunState::Pausing);
        rt.block.store(false, Ordering::Release);
        let paused = wait(&e, &run.id, RunState::Paused);
        assert_eq!(paused.current_step, 1);
        e.resume(&run.id, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        e.reject(&run.id).unwrap();
        assert!(e.approve(&run.id, "content-v1", rt).is_err());
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn interrupted_disk_state_never_autoruns() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        e.edit(|state| {
            state.runs.get_mut(&run.id).unwrap().state = RunState::Running;
            Ok(())
        })
        .unwrap();
        drop(e);
        let reopened = Engine::open(&dir).unwrap();
        let saved = reopened.get(&run.id).unwrap();
        assert_eq!(saved.state, RunState::Interrupted);
        assert!(saved.review_hash.is_none());
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        reopened.resume(&run.id, rt).unwrap();
        wait(&reopened, &run.id, RunState::AwaitingApproval);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn reviewed_changes_apply_without_provider_credentials() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        rt.credentials_unavailable.store(true, Ordering::Release);
        assert!(rt.preflight(&input()).is_err());
        e.edit(|state| {
            state.runs.get_mut(&run.id).unwrap().state = RunState::Paused;
            Ok(())
        })
        .unwrap();
        assert!(e.resume(&run.id, rt.clone()).is_err());
        e.edit(|state| {
            state.runs.get_mut(&run.id).unwrap().state = RunState::AwaitingApproval;
            Ok(())
        })
        .unwrap();
        e.approve(&run.id, "content-v1", rt.clone()).unwrap();
        assert_eq!(rt.applies.load(Ordering::SeqCst), 1);
        assert_eq!(e.get(&run.id).unwrap().state, RunState::Applied);
        assert!(e
            .get(&run.id)
            .unwrap()
            .events
            .iter()
            .any(|event| event.kind == "applyPreflightWarning"));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unclassified_failure_or_panic_requires_recovery_even_with_refusal_wording() {
        for status in ["apply-unknown", "apply-panic"] {
            let (e, dir) = fixture();
            let rt = Fake::new();
            let run = e.start(input(), rt.clone()).unwrap();
            wait(&e, &run.id, RunState::AwaitingApproval);
            *rt.recovery_status.lock().unwrap() = status.into();
            assert!(e.approve(&run.id, "content-v1", rt.clone()).is_err());
            let failed = e.get(&run.id).unwrap();
            assert_eq!(failed.state, RunState::RecoveryRequired);
            assert!(failed.review_hash.is_none());
            assert!(e.resume(&run.id, rt.clone()).is_err());
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn cleanup_preserves_review_and_paused_states_across_reopen() {
        for status in [
            RunState::AwaitingApproval,
            RunState::ReviewFailed,
            RunState::Paused,
        ] {
            let (e, dir) = fixture();
            let rt = Fake::new();
            let run = e.start(input(), rt.clone()).unwrap();
            wait(&e, &run.id, RunState::AwaitingApproval);
            e.edit(|s| {
                s.runs.get_mut(&run.id).unwrap().state = status.clone();
                Ok(())
            })
            .unwrap();
            let before = e.get(&run.id).unwrap();
            e.stop_active().unwrap();
            drop(e);
            let restored = Engine::open(&dir).unwrap().get(&run.id).unwrap();
            assert_eq!(restored.state, status);
            assert_eq!(restored.review_hash, before.review_hash);
            assert_eq!(restored.outputs.len(), before.outputs.len());
            assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn cleanup_cancels_only_running_provider() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        rt.block.store(true, Ordering::Release);
        let run = e.start(input(), rt.clone()).unwrap();
        while !rt.started.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        e.stop_active().unwrap();
        assert_eq!(e.get(&run.id).unwrap().state, RunState::Cancelling);
        rt.block.store(false, Ordering::Release);
        wait(&e, &run.id, RunState::Cancelled);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn typed_receiptless_apply_refusal_retains_review_for_explicit_retry() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        rt.refusal.store(true, Ordering::Release);
        assert!(e.approve(&run.id, "content-v1", rt.clone()).is_err());
        let refused = e.get(&run.id).unwrap();
        assert_eq!(refused.state, RunState::AwaitingApproval);
        assert_eq!(refused.review_hash.as_deref(), Some("content-v1"));
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        assert!(refused.events.iter().any(|e| e.kind == "applyRefused"));
        rt.refusal.store(false, Ordering::Release);
        e.approve(&run.id, "content-v1", rt.clone()).unwrap();
        assert_eq!(rt.applies.load(Ordering::SeqCst), 1);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn apply_preflight_conflict_retains_approval_and_never_calls_apply() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        rt.apply_conflict.store(true, Ordering::Release);
        assert!(e.approve(&run.id, "content-v1", rt.clone()).is_err());
        let run = e.get(&run.id).unwrap();
        assert_eq!(run.state, RunState::AwaitingApproval);
        assert_eq!(run.review_hash.as_deref(), Some("content-v1"));
        assert!(run.error.unwrap().contains("Original changed"));
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn deletion_is_explicit_and_protects_active_and_recovery_states() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        rt.block.store(true, Ordering::Release);
        let run = e.start(input(), rt.clone()).unwrap();
        assert!(e.delete(&run.id, rt.clone()).is_err());
        assert_eq!(rt.deletions.load(Ordering::SeqCst), 0);
        rt.block.store(false, Ordering::Release);
        wait(&e, &run.id, RunState::AwaitingApproval);
        e.edit(|s| {
            s.runs.get_mut(&run.id).unwrap().state = RunState::RecoveryRequired;
            Ok(())
        })
        .unwrap();
        assert!(e.delete(&run.id, rt.clone()).is_err());
        e.edit(|s| {
            s.runs.get_mut(&run.id).unwrap().state = RunState::Rejected;
            Ok(())
        })
        .unwrap();
        e.delete(&run.id, rt.clone()).unwrap();
        assert_eq!(rt.deletions.load(Ordering::SeqCst), 1);
        assert!(e.get(&run.id).is_err());
        drop(e);
        assert!(Engine::open(&dir).unwrap().list().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn failed_review_keeps_findings_and_requires_explicit_human_override() {
        let (e, dir) = fixture();
        let rt = Arc::new(Fake {
            hash: Mutex::new("hash".into()),
            block: AtomicBool::new(false),
            started: AtomicBool::new(false),
            applies: AtomicU64::new(0),
            review: false,
            apply_conflict: AtomicBool::new(false),
            credentials_unavailable: AtomicBool::new(false),
            refusal: AtomicBool::new(false),
            deletions: AtomicU64::new(0),
            saw_findings: AtomicBool::new(false),
            recovery_status: Mutex::new("none".into()),
        });
        let run = e.start(input(), rt.clone()).unwrap();
        let failed = wait(&e, &run.id, RunState::ReviewFailed);
        assert!(failed.outputs.iter().any(|o| o.step_id == "review"));
        assert_eq!(failed.review_hash.as_deref(), Some("hash"));
        assert_eq!(failed.omissions[0].path, "build/generated.js");
        assert!(failed.snapshot.as_ref().unwrap().omissions.is_empty());
        assert!(e.approve(&run.id, "hash", rt.clone()).is_err());
        for round in 1..=2 {
            e.send_findings_back(&run.id, rt.clone()).unwrap();
            let reviewed = wait(&e, &run.id, RunState::ReviewFailed);
            assert_eq!(reviewed.review_round, round);
        }
        assert!(rt.saw_findings.load(Ordering::Acquire));
        assert!(e.send_findings_back(&run.id, rt.clone()).is_err());
        assert!(e.resume(&run.id, rt.clone()).is_err());
        let approval = e.review_anyway(&run.id).unwrap();
        assert_eq!(approval.state, RunState::AwaitingApproval);
        assert!(approval.events.iter().any(|ev| ev.kind == "reviewOverride"));
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        e.approve(&run.id, "hash", rt.clone()).unwrap();
        assert_eq!(rt.applies.load(Ordering::SeqCst), 1);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn intermediate_findings_continue_explicitly_and_require_provider_preflight() {
        for planner in [true, false] {
            let (e, dir) = fixture();
            let mut value = Fake::new();
            Arc::get_mut(&mut value).unwrap().review = false;
            let rt = value;
            let mut spec = input();
            let mut extra = spec.workflow.steps[1].clone();
            extra.id = if planner { "planner" } else { "extra-review" }.into();
            if planner {
                spec.workflow.steps.insert(0, extra);
            } else {
                spec.workflow.steps.push(extra);
            }
            let run = e.start(spec, rt.clone()).unwrap();
            let failed = wait(&e, &run.id, RunState::ReviewFailed);
            assert_eq!(failed.current_step, if planner { 0 } else { 1 });
            assert!(e.review_anyway(&run.id).is_err());
            if planner {
                assert!(e.send_findings_back(&run.id, rt.clone()).is_err());
            }
            rt.credentials_unavailable.store(true, Ordering::Release);
            assert!(e.continue_after_findings(&run.id, rt.clone()).is_err());
            assert_eq!(e.get(&run.id).unwrap().current_step, failed.current_step);
            rt.credentials_unavailable.store(false, Ordering::Release);
            e.continue_after_findings(&run.id, rt.clone()).unwrap();
            let final_review = wait(&e, &run.id, RunState::ReviewFailed);
            assert_eq!(final_review.current_step, 2);
            assert!(final_review
                .events
                .iter()
                .any(|e| e.kind == "intermediateOverride"));
            assert!(final_review
                .outputs
                .iter()
                .any(|o| o.step_id == failed.workflow.steps[failed.current_step].id));
            assert!(e.continue_after_findings(&run.id, rt.clone()).is_err());
            e.review_anyway(&run.id).unwrap();
            assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn clean_rollback_retains_approval_only_if_isolated_hash_still_matches() {
        for changed in [false, true] {
            let (e, dir) = fixture();
            let rt = Fake::new();
            let run = e.start(input(), rt.clone()).unwrap();
            wait(&e, &run.id, RunState::AwaitingApproval);
            *rt.recovery_status.lock().unwrap() = if changed {
                "apply-rolled-back-changed"
            } else {
                "apply-rolled-back"
            }
            .into();
            assert!(e.approve(&run.id, "content-v1", rt.clone()).is_err());
            let after = e.get(&run.id).unwrap();
            assert_eq!(
                after.state,
                if changed {
                    RunState::RecoveryRequired
                } else {
                    RunState::AwaitingApproval
                }
            );
            assert_eq!(
                after.review_hash.as_deref(),
                if changed { None } else { Some("content-v1") }
            );
            if !changed {
                *rt.recovery_status.lock().unwrap() = "none".into();
                e.approve(&run.id, "content-v1", rt.clone()).unwrap();
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn explicit_review_again_refreshes_hash_without_rerunning_implementer() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        *rt.hash.lock().unwrap() = "content-v2".into();
        rt.credentials_unavailable.store(true, Ordering::Release);
        assert!(e.review_again(&run.id, rt.clone()).is_err());
        rt.credentials_unavailable.store(false, Ordering::Release);
        e.review_again(&run.id, rt.clone()).unwrap();
        let after = wait(&e, &run.id, RunState::AwaitingApproval);
        assert_eq!(after.review_hash.as_deref(), Some("content-v2"));
        assert_eq!(
            after
                .outputs
                .iter()
                .filter(|o| o.step_id == "implement")
                .count(),
            1
        );
        assert_eq!(rt.applies.load(Ordering::SeqCst), 0);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn applied_warnings_and_recovery_conflicts_are_persisted_publicly() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        e.approve(&run.id, "content-v1", rt.clone()).unwrap();
        let applied = e.get(&run.id).unwrap();
        assert!(applied
            .warnings
            .iter()
            .any(|w| w.contains("Another program")));
        assert!(applied.events.iter().any(|e| e.kind == "applyWarning"));
        assert_eq!(e.summaries()[0].warnings, applied.warnings);
        e.edit(|s| {
            s.runs.get_mut(&run.id).unwrap().state = RunState::RecoveryRequired;
            Ok(())
        })
        .unwrap();
        *rt.recovery_status.lock().unwrap() = "conflicts".into();
        assert!(e.recover(&run.id, rt.clone()).is_err());
        drop(e);
        let reopened = Engine::open(&dir).unwrap();
        assert_eq!(
            reopened.get(&run.id).unwrap().recovery_conflicts,
            vec!["a.txt"]
        );
        assert_eq!(reopened.summaries()[0].recovery_conflicts, vec!["a.txt"]);
        assert!(reopened.delete(&run.id, rt).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn interrupted_deletion_can_only_be_deleted_again() {
        let (e, dir) = fixture();
        let rt = Fake::new();
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        e.edit(|s| {
            s.runs.get_mut(&run.id).unwrap().state = RunState::Deleting;
            Ok(())
        })
        .unwrap();
        drop(e);
        let reopened = Engine::open(&dir).unwrap();
        assert_eq!(
            reopened.get(&run.id).unwrap().state,
            RunState::DeletionIncomplete
        );
        assert!(reopened.resume(&run.id, rt.clone()).is_err());
        assert!(reopened.cancel(&run.id).is_err());
        assert!(reopened.reject(&run.id).is_err());
        reopened.delete(&run.id, rt.clone()).unwrap();
        assert!(reopened.get(&run.id).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    struct FallbackFake {
        inner: Arc<Fake>,
        calls: Mutex<Vec<String>>,
        quota: Vec<String>,
        paid: Vec<String>,
        mutate: bool,
        cancel_quota: bool,
    }
    impl Runtime for FallbackFake {
        fn preflight(&self, s: &StartSpec) -> Result<String, String> {
            self.inner.preflight(s)
        }
        fn prepare(&self, r: &Run, c: Arc<AtomicBool>) -> Result<Snapshot, String> {
            self.inner.prepare(r, c)
        }
        fn execute(
            &self,
            r: &Run,
            s: &Step,
            c: Arc<AtomicBool>,
            e: &(dyn Fn(Event) + Send + Sync),
        ) -> Result<StepOutput, String> {
            self.inner.execute(r, s, c, e)
        }
        fn execute_checked(
            &self,
            r: &Run,
            s: &Step,
            c: Arc<AtomicBool>,
            e: &(dyn Fn(Event) + Send + Sync),
        ) -> Result<StepOutput, ExecutionFailure> {
            self.calls.lock().unwrap().push(s.account_id.clone());
            if s.account_id == "other-error" {
                return Err(ExecutionFailure {
                    kind: FailureKind::Other,
                    message: "Unrecognized error says quota limit in arbitrary text".into(),
                });
            }
            if self.quota.contains(&s.account_id) {
                self.inner.started.store(true, Ordering::Release);
                while self.inner.block.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(2));
                }
                if self.mutate {
                    *self.inner.hash.lock().unwrap() = "partial-work".into();
                }
                if self.cancel_quota {
                    c.store(true, Ordering::Release);
                }
                return Err(ExecutionFailure {
                    kind: FailureKind::Quota,
                    message: "Structured quota fixture".into(),
                });
            }
            self.execute(r, s, c, e).map_err(Into::into)
        }
        fn fallback_subscription(
            &self,
            _: &Run,
            id: &str,
            _: Arc<AtomicBool>,
        ) -> Result<SubscriptionStatus, String> {
            Ok(if self.paid.iter().any(|x| x == id) {
                SubscriptionStatus::RequiresApproval("Billing unknown or API usage".into())
            } else {
                SubscriptionStatus::VerifiedSubscription
            })
        }
        fn changes(&self, r: &Run) -> Result<Vec<Change>, String> {
            self.inner.changes(r)
        }
        fn hash(&self, r: &Run) -> Result<String, String> {
            self.inner.hash(r)
        }
        fn apply(&self, r: &Run, h: &str) -> Result<ApplyReport, String> {
            self.inner.apply(r, h)
        }
    }
    fn fallback_fake(
        quota: &[&str],
        paid: &[&str],
        mutate: bool,
        cancel_quota: bool,
    ) -> Arc<FallbackFake> {
        Arc::new(FallbackFake {
            inner: Fake::new(),
            calls: Mutex::new(vec![]),
            quota: quota.iter().map(|s| s.to_string()).collect(),
            paid: paid.iter().map(|s| s.to_string()).collect(),
            mutate,
            cancel_quota,
        })
    }
    #[test]
    fn quota_fallback_order_is_bounded_and_preserves_partial_copy() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&["a", "c"], &[], true, false);
        let mut spec = input();
        spec.workflow.steps[0].fallback_account_ids = vec!["c".into(), "d".into()];
        let run = e.start(spec, rt.clone()).unwrap();
        let done = wait(&e, &run.id, RunState::AwaitingApproval);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "c", "d", "b"]);
        assert_eq!(done.review_hash.as_deref(), Some("partial-work"));
        assert_eq!(
            done.events
                .iter()
                .filter(|e| e.kind == "accountSwitched")
                .count(),
            2
        );
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unknown_billing_waits_for_explicit_consent_and_survives_restart() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&["a"], &["api"], true, false);
        let mut spec = input();
        spec.workflow.steps[0].fallback_account_ids = vec!["api".into()];
        let run = e.start(spec, rt.clone()).unwrap();
        let pending = wait(&e, &run.id, RunState::AccountRequired);
        assert_eq!(
            pending
                .account_progress
                .unwrap()
                .pending_account_id
                .as_deref(),
            Some("api")
        );
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a"]);
        drop(e);
        let e = Engine::open(&dir).unwrap();
        assert_eq!(e.summaries()[0].state, RunState::AccountRequired);
        assert!(e
            .use_fallback(&run.id, "unselected", true, rt.clone())
            .is_err());
        assert!(e.use_fallback(&run.id, "api", false, rt.clone()).is_err());
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a"]);
        e.use_fallback(&run.id, "api", true, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "api", "b"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn exhausted_pool_requires_explicit_retry_and_never_cycles_automatically() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&["a", "c"], &[], true, false);
        let mut spec = input();
        spec.workflow.steps[0].fallback_account_ids = vec!["c".into()];
        let run = e.start(spec, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AccountRequired);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "c"]);
        assert!(e.resume(&run.id, rt.clone()).is_err());
        e.use_fallback(&run.id, "a", false, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AccountRequired);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "c", "a"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn quota_never_switches_after_cancel_or_readonly_mutation() {
        for cancel in [false, true] {
            let (e, dir) = fixture();
            let rt = fallback_fake(&["b"], &[], !cancel, cancel);
            let mut spec = input();
            spec.workflow.steps[1].fallback_account_ids = vec!["c".into()];
            let run = e.start(spec, rt.clone()).unwrap();
            wait(
                &e,
                &run.id,
                if cancel {
                    RunState::Cancelled
                } else {
                    RunState::Failed
                },
            );
            assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "b"]);
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn resume_cannot_accept_a_modified_read_only_baseline() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&["b"], &[], true, false);
        let run = e.start(input(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::Failed);
        e.resume(&run.id, rt.clone()).unwrap();
        let failed = wait(&e, &run.id, RunState::Failed);
        assert!(failed.error.unwrap().contains("Read-only files changed"));
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "b"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn cancelled_backup_needs_new_consent_before_retry() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&["a"], &["api"], true, false);
        let mut spec = input();
        spec.workflow.steps[0].fallback_account_ids = vec!["api".into()];
        let run = e.start(spec, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AccountRequired);
        e.edit(|state| {
            let current = state.runs.get_mut(&run.id).unwrap();
            current.state = RunState::Cancelled;
            current
                .account_progress
                .as_mut()
                .unwrap()
                .selected_account_id = "api".into();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            e.resume(&run.id, rt.clone()).unwrap().state,
            RunState::AccountRequired
        );
        assert!(e.use_fallback(&run.id, "api", false, rt.clone()).is_err());
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn reviewer_findings_are_not_quota_and_invalid_pools_are_rejected() {
        let (e, dir) = fixture();
        let mut rt = fallback_fake(&[], &[], false, false);
        Arc::get_mut(&mut Arc::get_mut(&mut rt).unwrap().inner)
            .unwrap()
            .review = false;
        let mut spec = input();
        spec.workflow.steps[1].fallback_account_ids = vec!["c".into()];
        let run = e.start(spec.clone(), rt.clone()).unwrap();
        wait(&e, &run.id, RunState::ReviewFailed);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a", "b"]);
        spec.workflow.steps[1].fallback_account_ids = vec!["b".into()];
        assert!(e.start(spec.clone(), rt.clone()).is_err());
        spec.workflow.steps[1].fallback_account_ids = vec!["c".into(), "c".into()];
        assert!(e.start(spec, rt).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn pause_during_quota_attempt_prevents_automatic_fallback() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&["a"], &[], true, false);
        rt.inner.block.store(true, Ordering::Release);
        let mut spec = input();
        spec.workflow.steps[0].fallback_account_ids = vec!["c".into()];
        let run = e.start(spec, rt.clone()).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while !rt.inner.started.load(Ordering::Acquire) {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(2));
        }
        e.pause(&run.id).unwrap();
        rt.inner.block.store(false, Ordering::Release);
        wait(&e, &run.id, RunState::Paused);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a"]);
        e.resume(&run.id, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AccountRequired);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["a"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unrecognized_provider_error_allows_manual_selection_but_never_auto_switches() {
        let (e, dir) = fixture();
        let rt = fallback_fake(&[], &[], false, false);
        let mut spec = input();
        spec.workflow.steps[0].account_id = "other-error".into();
        spec.workflow.steps[0].fallback_account_ids = vec!["c".into()];
        let run = e.start(spec, rt.clone()).unwrap();
        let waiting = wait(&e, &run.id, RunState::AccountRequired);
        let progress = waiting.account_progress.unwrap();
        assert!(!progress.requires_approval);
        assert!(progress.pending_account_id.is_none());
        assert!(progress.exhausted_account_ids.is_empty());
        assert_eq!(*rt.calls.lock().unwrap(), vec!["other-error"]);
        e.use_fallback(&run.id, "c", false, rt.clone()).unwrap();
        wait(&e, &run.id, RunState::AwaitingApproval);
        assert_eq!(*rt.calls.lock().unwrap(), vec!["other-error", "c", "b"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
