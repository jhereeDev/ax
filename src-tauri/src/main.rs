#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod web_preview;
mod agent_commands;
use lean_ide::wsl;
use lean_ide::{
    language::LanguageSession,
    services::{self, ImageData, WatchHandle},
    settings::{self, Recovery, SettingsFile},
    terminal::{Output, Sessions, Stopped},
    windows::{self, requested_folder, Slot},
    workspace::Workspace,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{ipc::Channel, Emitter, Manager, State};

#[derive(Default)]
struct AppState {
    workspace: Mutex<Option<Workspace>>,
    remote: Mutex<Option<Arc<Remote>>>,
    switch: Mutex<()>,
    cleaning: AtomicBool,
    /// Locked after `workspace` when both are needed.
    watch: Mutex<Option<WatchHandle>>,
    sessions: Sessions,
    language: Mutex<Option<LanguageSession>>,
}

struct Startup(Mutex<Option<String>>);

struct Remote {
    client: Arc<wsl::Client>,
    root: String,
    public: String,
    events: Arc<Mutex<RemoteEvents>>,
}
#[derive(Default)]
struct RemoteEvents {
    terminals: HashMap<u64, (Channel<tauri::ipc::Response>, Channel<Lifecycle>)>,
    language: Option<Channel<String>>,
    watch: Option<Channel<WorkspaceChanges>>,
    disconnected: bool,
    public_root: String,
    starting: HashSet<u64>,
    cancelled: HashSet<u64>,
}
#[derive(Clone, serde::Serialize)]
struct WslDisconnected {
    root: String,
    message: String,
}
impl RemoteEvents {
    fn disconnect(&mut self, message: String) -> Option<WslDisconnected> {
        if self.disconnected {
            return None;
        }
        self.disconnected = true;
        for (_, (_, life)) in self.terminals.drain() {
            let _ = life.send(Lifecycle::Error {
                message: message.clone(),
            });
        }
        self.starting.clear();
        self.cancelled.clear();
        if let Some(ch) = self.language.take() {
            let _ = ch.send(lean_ide::language::EXITED.into());
        }
        self.watch.take();
        Some(WslDisconnected {
            root: self.public_root.clone(),
            message,
        })
    }
}
fn remote(state: &AppState) -> Option<Arc<Remote>> {
    state.remote.lock().unwrap().clone()
}
fn forward(events: &Mutex<RemoteEvents>, distro: &str, event: wsl::Event, app: &tauri::AppHandle) {
    let mut slots = events.lock().unwrap();
    match event {
        wsl::Event::Terminal { session, output } => {
            if let Some((out, life)) = slots.terminals.get(&session) {
                match output {
                    Output::Data(bytes) => {
                        let _ = out.send(tauri::ipc::Response::new(bytes));
                    }
                    Output::Closed { exit_code } => {
                        let _ = life.send(Lifecycle::Closed { exit_code });
                    }
                    Output::Error(message) => {
                        let _ = life.send(Lifecycle::Error { message });
                    }
                }
            }
        }
        wsl::Event::WorkspaceChanged { root, paths } => {
            if let Some(ch) = &slots.watch {
                let _ = ch.send(WorkspaceChanges {
                    root: wsl::public_root(distro, &root),
                    paths,
                });
            }
        }
        wsl::Event::Language { message } => {
            if let Some(ch) = &slots.language {
                let _ = ch.send(message);
            }
        }
        wsl::Event::Disconnected { message } => {
            app.state::<agent_commands::AgentState>().terminals.lock().unwrap().clear();app.state::<agent_commands::AgentState>().peer_refs.lock().unwrap().clear();agent_commands::refresh_uses(&app.clone());
            let payload = slots.disconnect(message);
            drop(slots);
            if let Some(payload) = payload {
                let _ = app.emit_to("main", "wsl-disconnected", payload);
            }
        }
    }
}
async fn remote_call<T: serde::de::DeserializeOwned + Send + 'static>(
    remote: Arc<Remote>,
    method: &'static str,
    args: Value,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        serde_json::from_value(remote.client.call(method, args)?).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn list_wsl_distributions() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(wsl::distributions)
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Lifecycle {
    Closed { exit_code: u32 },
    Error { message: String },
}

#[derive(serde::Serialize)]
#[serde(rename_all="camelCase")]
struct StopReply {
    cleanup_confirmed: bool,
    state: &'static str,
    warning: Option<String>,
}

fn workspace(state: &AppState) -> Result<Workspace, String> {
    state
        .workspace
        .lock()
        .map_err(|_| "Workspace lock failed")?
        .clone()
        .ok_or("Open a workspace first.".into())
}

#[tauri::command]
fn windows_build_number() -> Result<Option<u32>, String> {
    lean_ide::platform::windows_build_number()
}

#[tauri::command]
async fn open_workspace(path: String, app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire) {
            return Err("Workspace is closing. Try again shortly.".into());
        }
        if agent_commands::active(&app) { return Err("Pause or stop workflows before switching workspace.".into()); }
        state.sessions.if_idle(|| ())?;
        if remote(&state).is_some_and(|r| !r.events.lock().unwrap().terminals.is_empty()) {
            return Err("Stop all terminals before switching workspace.".into());
        }
        let old;
        let root;
        if let Some((distro, path)) =
            wsl::parse_public_root(&path).or_else(|| wsl::parse_unc(&path))
        {
            let helper = std::fs::read(
                app.path()
                    .resource_dir()
                    .map_err(|e| e.to_string())?
                    .join("lean-ide-bridge"),
            )
            .map_err(|e| format!("WSL helper unavailable: {e}"))?;
            let events = Arc::new(Mutex::new(RemoteEvents {
                public_root: wsl::public_root(&distro, &path),
                ..Default::default()
            }));
            let sink = events.clone();
            let name = distro.clone();
            let event_app = app.clone();
            let client = Arc::new(wsl::Client::launch(&distro, &helper, move |event| {
                forward(&sink, &name, event, &event_app)
            })?);
            let linux: String =
                serde_json::from_value(client.call("open_workspace", json!({"path":path}))?)
                    .map_err(|e| e.to_string())?;
            root = wsl::public_root(&distro, &linux);
            {
                let mut slots = events.lock().unwrap();
                if slots.disconnected {
                    return Err(
                        "WSL disconnected while opening the folder. Reconnect to try again.".into(),
                    );
                }
                slots.public_root = root.clone();
            }
            old = state.remote.lock().unwrap().replace(Arc::new(Remote {
                client,
                root: linux,
                public: root.clone(),
                events,
            }));
            state.workspace.lock().unwrap().take();
        } else {
            let ws = Workspace::open(&path)?;
            root = ws.root().to_string_lossy().into_owned();
            *state.workspace.lock().unwrap() = Some(ws);
            old = state.remote.lock().unwrap().take();
        }
        state.watch.lock().unwrap().take();
        state.language.lock().unwrap().take();
        drop(old);
        Ok(root)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_directory(path: String, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "list_directory", json!({"path":path})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || ws.list(&path).map(|v| json!(v)))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn read_file(path: String, state: State<'_, AppState>) -> Result<String, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "read_file", json!({"path":path})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || ws.read(&path))
        .await
        .map_err(|e| e.to_string())?
}
#[derive(serde::Serialize)]
struct Document {
    path: String,
    text: String,
}
#[tauri::command]
async fn read_document(path: String, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "read_document", json!({"path":path})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let (path, text) = ws.document(&path)?;
        Ok(json!(Document { path, text }))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn save_file(
    workspace_root: String,
    path: String,
    expected: String,
    text: String,
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    if remote(&app.state::<AppState>()).is_some() {
        return remote_change(
            app,
            Some(workspace_root.clone()),
            "save_file",
            json!({"path":path,"expected":expected,"text":text}),
        )
        .await;
    }
    change(app, Some(workspace_root), move |ws| {
        ws.save(&path, &expected, &text)
    })
    .await
}

async fn remote_change<T: serde::de::DeserializeOwned + Send + 'static>(
    app: tauri::AppHandle,
    expected: Option<String>,
    method: &'static str,
    mut args: Value,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire) {
            return Err("Workspace is closing. Try again shortly.".into());
        }
        let r = remote(&state).ok_or("Workspace changed.")?;
        if expected.is_some_and(|v| v != r.public) {
            return Err("Workspace changed; nothing was modified.".into());
        }
        args["workspaceRoot"] = json!(r.root);
        serde_json::from_value(r.client.call(method, args)?).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Modify the workspace while holding its lock, so a switch cannot redirect the operation.
async fn change<T: Send + 'static>(
    app: tauri::AppHandle,
    workspace_root: Option<String>,
    action: impl FnOnce(&Workspace) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire) {
            return Err("Workspace is closing. Try again shortly.".into());
        }
        let guard = state
            .workspace
            .lock()
            .map_err(|_| "Workspace lock failed")?;
        let ws = guard.as_ref().ok_or("Open a workspace first.")?;
        if workspace_root.is_some_and(|root| ws.root().to_string_lossy() != root) {
            return Err("Workspace changed; nothing was modified.".into());
        }
        action(ws)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn create_entry(
    workspace_root: Option<String>,
    path: String,
    directory: bool,
    app: tauri::AppHandle,
) -> Result<(), String> {
    if remote(&app.state::<AppState>()).is_some() {
        return remote_change(
            app,
            workspace_root.clone(),
            "create_entry",
            json!({"path":path,"directory":directory}),
        )
        .await;
    }
    change(app, workspace_root, move |ws| {
        services::create(ws, &path, directory)
    })
    .await
}
#[tauri::command]
async fn rename_entry(
    workspace_root: Option<String>,
    from: String,
    to: String,
    app: tauri::AppHandle,
) -> Result<(), String> {
    if remote(&app.state::<AppState>()).is_some() {
        return remote_change(
            app,
            workspace_root.clone(),
            "rename_entry",
            json!({"from":from,"to":to}),
        )
        .await;
    }
    change(app, workspace_root, move |ws| {
        services::rename(ws, &from, &to)
    })
    .await
}
#[tauri::command]
async fn trash_entry(
    workspace_root: Option<String>,
    path: String,
    app: tauri::AppHandle,
) -> Result<String, String> {
    if remote(&app.state::<AppState>()).is_some() {
        return remote_change(
            app,
            workspace_root.clone(),
            "trash_entry",
            json!({"path":path}),
        )
        .await;
    }
    change(app, workspace_root, move |ws| services::trash(ws, &path)).await
}
#[tauri::command]
async fn git_branch(state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "git_branch", json!({})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || ws.branch().map(|v| json!(v)))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn git_compare(path: String, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "git_compare", json!({"path":path})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || ws.compare(&path).map(|v| json!(v)))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn git_revert(
    workspace_root: String,
    path: String,
    expected: String,
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    if remote(&app.state::<AppState>()).is_some() {
        return remote_change(
            app,
            Some(workspace_root),
            "git_revert",
            json!({"path":path,"expected":expected}),
        )
        .await;
    }
    change(app, Some(workspace_root), move |ws| {
        services::git_revert(ws, &path, &expected)
    })
    .await
}
/// Close the project but keep the window. The page stops its terminals first.
#[tauri::command]
async fn close_workspace(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire) {
            return Err("Workspace is closing. Try again shortly.".into());
        }
        if agent_commands::active(&app) {
            return Err("Pause or stop workflows before closing the project.".into());
        }
        state.sessions.if_idle(|| ())?;
        if remote(&state).is_some_and(|r| !r.events.lock().unwrap().terminals.is_empty()) {
            return Err("Stop all terminals before closing the project.".into());
        }
        let old = state.remote.lock().unwrap().take();
        state.workspace.lock().unwrap().take();
        state.watch.lock().unwrap().take();
        state.language.lock().unwrap().take();
        if let Some(remote) = old {
            let _ = remote.client.stop();
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
/// Start another AX window as its own process, so projects cannot affect each other.
#[tauri::command]
async fn open_window(path: Option<String>, recover: Option<bool>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = std::process::Command::new(program);
        if let Some(path) = path {
            if path.is_empty() || path.len() > 4096 {
                return Err("Choose a folder to open.".into());
            }
            command.args(["--open", &path]);
        } else if recover == Some(true) {
            command.arg("--recover");
        } else {
            command.arg("--new");
        }
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not open a new window: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}
/// How many closed windows still hold unsaved drafts.
#[tauri::command]
async fn abandoned_drafts(app: tauri::AppHandle) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let own = app.state::<Slot>().index();
        Ok(windows::abandoned_drafts(&data_dir(&app)?, own))
    })
    .await
    .map_err(|e| e.to_string())?
}
/// The folder this window was asked to open. Consumed once, so a reload does not repeat it.
#[tauri::command]
fn startup_folder(state: State<'_, Startup>) -> Option<String> {
    state.0.lock().unwrap().take()
}
#[tauri::command]
async fn git_stage(
    workspace_root: Option<String>,
    path: String,
    staged: bool,
    reviewed: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    if remote(&app.state::<AppState>()).is_some() {
        return remote_change(
            app,
            workspace_root.clone(),
            "git_stage",
            json!({"path":path,"staged":staged,"reviewed":reviewed}),
        )
        .await;
    }
    change(app, workspace_root, move |ws| {
        match &reviewed {
            Some(seen) if staged => services::git_accept(ws, &path, seen),
            _ => services::git_stage(ws, &path, staged),
        }
    })
    .await
}
#[tauri::command]
async fn search_workspace(query: String, state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "search_workspace", json!({"query":query})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || services::search(&ws, &query).map(|v| json!(v)))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn read_image(path: String, state: State<'_, AppState>) -> Result<ImageData, String> {
    if let Some(r) = remote(&state) {
        return tauri::async_runtime::spawn_blocking(move || {
            r.client.read_image(json!({"path":path}))
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || services::image(&ws, &path))
        .await
        .map_err(|e| e.to_string())?
}
#[derive(Clone, serde::Serialize)]
struct WorkspaceChanges {
    root: String,
    paths: Vec<String>,
}
/// Empty paths signal an unknown change and require a complete refresh.
#[tauri::command]
async fn watch_workspace(
    changed: Channel<WorkspaceChanges>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire) {
            return Err("Workspace is closing. Try again shortly.".into());
        }

        if let Some(r) = remote(&state) {
            r.events.lock().unwrap().watch = Some(changed);
            r.client.call("watch_workspace", json!({}))?;
            return Ok(());
        }
        let ws = workspace(&state)?;
        let root = ws.root().to_string_lossy().into_owned();
        // Registering can take a while on a large tree, so no lock is held.
        let handle = services::watch_paths(&ws, move |paths| {
            let _ = changed.send(WorkspaceChanges {
                root: root.clone(),
                paths,
            });
        })?;
        let current = state
            .workspace
            .lock()
            .map_err(|_| "Workspace lock failed")?;
        if current.as_ref().map(|c| c.root()) != Some(ws.root()) {
            return Err("Workspace changed; the watch was not started.".into());
        }
        *state.watch.lock().map_err(|_| "Watch lock failed")? = Some(handle);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn git_changes(state: State<'_, AppState>) -> Result<Value, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "git_changes", json!({})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || ws.changes().map(|v| json!(v)))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn git_diff(path: String, state: State<'_, AppState>) -> Result<String, String> {
    if let Some(r) = remote(&state) {
        return remote_call(r, "git_diff", json!({"path":path})).await;
    }
    let ws = workspace(&state)?;
    tauri::async_runtime::spawn_blocking(move || ws.diff(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_terminal(
    id: u64,
    account_id: Option<String>,
    login: Option<bool>,
    profile: String,
    args: Option<Vec<String>>,
    rows: u16,
    cols: u16,
    output: Channel<tauri::ipc::Response>,
    lifecycle: Channel<Lifecycle>,
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let switching=state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire){return Err("Workspace is closing. Try again shortly.".into());}
        let mut tools_warning:Option<String>=None;
        let mut lease:Option<agent_commands::AccountLease>=None;let mut environment=None;let mut args=args.unwrap_or_default();let mut profile=profile;
        let account=if let Some(account_id)=account_id {
          let runtime=remote(&state).and_then(|r|wsl::parse_public_root(&r.public)).map(|(d,_)|format!("wsl:{d}")).unwrap_or_else(||"native".into());
          let account=agent_commands::terminal_account(&app,&account_id,&runtime)?;
          lease=Some(agent_commands::AccountLease::reserve(&app,id,&account_id)?);profile=account.provider.clone();Some(account)
        }else{None};
        let runtime=remote(&state).and_then(|r|wsl::parse_public_root(&r.public)).map(|(d,_)|format!("wsl:{d}")).unwrap_or_else(||"native".into());
        let peers=if matches!(profile.as_str(),"claude"|"codex")&&!login.unwrap_or(false){
            agent_commands::core(&app).and_then(|core|core.registry.list()).map(|list|list.accounts).unwrap_or_else(|e|{tools_warning=Some(format!("Peer accounts unavailable: {e}"));vec![]}).into_iter().map(|v|v.account).filter(|a|a.runtime==runtime&&matches!(a.provider.as_str(),"claude"|"codex")&&account.as_ref().is_none_or(|primary|primary.id!=a.id)).take(8).collect::<Vec<_>>()
        }else{vec![]};
        let mut peer_references=agent_commands::PeerReferences::reserve(&app,id,&peers)?;
        if let Some(r)=remote(&state){
          {let mut slots=r.events.lock().unwrap();if slots.disconnected{return Err("WSL disconnected. Reopen the folder.".into());}if slots.terminals.contains_key(&id){return Err("Terminal id already exists.".into());}slots.terminals.insert(id,(output,lifecycle));slots.starting.insert(id);}
          drop(switching);
          let result=r.client.call("start_terminal",json!({"id":id,"profile":profile,"args":args,"rows":rows,"cols":cols,"account":account,"login":login.unwrap_or(false),"peers":peers}));
          let cancelled={let mut slots=r.events.lock().unwrap();slots.starting.remove(&id);slots.cancelled.remove(&id)};
          if cancelled && result.is_ok(){
            let stopped=r.client.call("stop_terminal",json!({"id":id,"drain":false}));
            if let Ok(reply)=&stopped{if reply["cleanupConfirmed"]!=true{app.state::<agent_commands::AgentState>().failed_cleanup.lock().unwrap().insert(id,reply["warning"].as_str().unwrap_or("WSL startup cleanup could not be confirmed.").into());}}
            if let Err(error)=stopped {
              app.state::<agent_commands::AgentState>().failed_cleanup.lock().unwrap().insert(id,format!("WSL cancellation cleanup could not be confirmed: {error}"));
              peer_references.retain();if let Some(lease)=lease.as_mut(){lease.retain();}
              let _=r.client.stop();
              forward(&r.events,"",wsl::Event::Disconnected{message:format!("WSL cancellation could not be confirmed; helper stopped. Reopen the folder. {error}")},&app);
              r.events.lock().unwrap().terminals.remove(&id);
              return Err(error);
            }
            if app.state::<agent_commands::AgentState>().failed_cleanup.lock().unwrap().contains_key(&id){peer_references.retain();if let Some(lease)=lease.as_mut(){lease.retain();}}
            else{r.events.lock().unwrap().terminals.remove(&id);}
          }
          if result.as_ref().err().is_some_and(|e|e.starts_with("WSL did not answer")) {
            let _=r.client.stop();
            forward(&r.events,"",wsl::Event::Disconnected{message:"WSL startup timed out. The helper was stopped; reopen the folder.".into()},&app);
          }
          if result.is_err(){r.events.lock().unwrap().terminals.remove(&id);app.state::<agent_commands::AgentState>().terminals.lock().unwrap().remove(&id);agent_commands::forget_peers(&app.clone(),id);}
          if result.is_ok()&&!cancelled{peer_references.retain();if let Some(lease)=lease.as_mut(){lease.retain();}}
          return result.map(|value|value.as_str().map(str::to_owned).or(tools_warning));
        }
        if let Some(account)=account {match agent_commands::native_terminal(&account,workspace(&state)?.root(),login.unwrap_or(false)){Ok((given,env))=>{args=given;environment=Some(env);},Err(e)=>{app.state::<agent_commands::AgentState>().terminals.lock().unwrap().remove(&id);agent_commands::forget_peers(&app.clone(),id);return Err(e);}}}
        if !login.unwrap_or(false){
            let attached=data_dir(&app).and_then(|directory|lean_ide::terminal_bridge::attach(&directory.join("terminal-sessions"),id,workspace(&state)?.root(),&profile,peers,&mut args));
            if let Err(error)=attached{tools_warning=Some(format!("AX checkpoint tools unavailable: {error}"));}
        }
        let result=state.sessions.start_with_environment(
            id,
            &profile,
            &args,
            rows,
            cols,
            environment.as_ref(),
            || { let cwd=workspace(&state)?.root().to_path_buf(); drop(switching); Ok(cwd) },
            move |event| match event {
                Output::Data(bytes) => output.send(tauri::ipc::Response::new(bytes)).is_ok(),
                Output::Closed { exit_code } => {
                    lifecycle.send(Lifecycle::Closed { exit_code }).is_ok()
                }
                Output::Error(message) => lifecycle.send(Lifecycle::Error { message }).is_ok(),
            },
        );
        if result.is_err(){app.state::<agent_commands::AgentState>().terminals.lock().unwrap().remove(&id);agent_commands::forget_peers(&app.clone(),id);}
        if result.is_ok(){peer_references.retain();if let Some(lease)=lease.as_mut(){lease.retain();}}
        result.map(|_|tools_warning)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn terminal_write(id: u64, data: String, app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(r) = remote(&app.state::<AppState>()) {
            r.client
                .call("terminal_write", json!({"id":id,"data":data}))?;
            return Ok(());
        }
        // Input is registered before process spawn, so terminal queries can be answered during startup.
        app.state::<AppState>().sessions.write(id, &data)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn terminal_ack(id: u64, bytes: usize, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(r) = remote(&state) {
        return r
            .client
            .notify("terminal_ack", json!({"id":id,"bytes":bytes}));
    }
    state.sessions.ack(id, bytes)
}
#[tauri::command]
async fn terminal_resize(
    id: u64,
    rows: u16,
    cols: u16,
    app: tauri::AppHandle,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(r) = remote(&app.state::<AppState>()) {
            r.client
                .call("terminal_resize", json!({"id":id,"rows":rows,"cols":cols}))?;
            return Ok(());
        }
        app.state::<AppState>().sessions.resize(id, rows, cols)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn stop_terminal(id: u64, drain: bool, app: tauri::AppHandle) -> Result<StopReply, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(warning)=app.state::<agent_commands::AgentState>().failed_cleanup.lock().unwrap().get(&id).cloned(){
            return Ok(StopReply{state:"stopped".into(),warning:Some(warning),cleanup_confirmed:false});
        }
        if let Some(r) = remote(&app.state::<AppState>()) {
            if r.events.lock().unwrap().disconnected {
                r.events.lock().unwrap().terminals.remove(&id);
                app.state::<agent_commands::AgentState>().terminals.lock().unwrap().remove(&id);agent_commands::forget_peers(&app.clone(),id);
                return Ok(StopReply {
                    cleanup_confirmed:false,
                    state: "stopped",
                    warning: Some("WSL helper disconnected.".into()),
                });
            }
            let starting = {
                let mut slots = r.events.lock().unwrap();
                let starting = slots.starting.contains(&id);
                if starting {
                    slots.cancelled.insert(id);
                }
                starting
            };
            let reply = r
                .client
                .call("stop_terminal", json!({"id":id,"drain":drain}))?;
            let cancelling = starting || reply["state"] == "cancelling";
            let cleanup_confirmed=!cancelling && reply["cleanupConfirmed"]==true;
            if reply["state"]=="stopped"&&reply["cleanupConfirmed"]!=true {app.state::<agent_commands::AgentState>().failed_cleanup.lock().unwrap().insert(id,reply["warning"].as_str().unwrap_or("WSL cleanup could not be confirmed. Check source processes and restart AX.").into());}
            if cleanup_confirmed {
                r.events.lock().unwrap().terminals.remove(&id);
                app.state::<agent_commands::AgentState>().terminals.lock().unwrap().remove(&id);agent_commands::forget_peers(&app.clone(),id);
            }
            return Ok(StopReply {
                cleanup_confirmed,
                state: if cancelling { "cancelling" } else { "stopped" },
                warning: reply["warning"].as_str().map(str::to_owned),
            });
        }
        Ok(match app.state::<AppState>().sessions.stop(id, drain)? {
            Stopped::Cancelling => StopReply {
                cleanup_confirmed:false,
                state: "cancelling",
                warning: None,
            },
            Stopped::Done { warning } => { app.state::<agent_commands::AgentState>().terminals.lock().unwrap().remove(&id);agent_commands::forget_peers(&app.clone(),id);StopReply {
                cleanup_confirmed:true,
                state: "stopped",
                warning,
            }},
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_language(output: Channel<String>, app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let settings = settings::load(&config_dir(&app)?)?.language;
        if !settings.enabled {
            return Err("Enable language support in Settings first.".into());
        }
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire) {
            return Err("Workspace is closing. Try again shortly.".into());
        }
        if let Some(r) = remote(&state) {
            r.events.lock().unwrap().language = Some(output);
            r.client.call(
                "start_language",
                json!({"command":settings.command,"args":settings.args}),
            )?;
            return Ok(());
        }
        let ws = state
            .workspace
            .lock()
            .map_err(|_| "Workspace lock failed")?;
        let ws = ws.as_ref().ok_or("Open a workspace first.")?;
        let mut slot = state.language.lock().map_err(|_| "Language lock failed")?;
        if slot.is_some() {
            return Err("A language server is already running.".into());
        }
        *slot = Some(LanguageSession::start(
            ws.root(),
            &settings.command,
            &settings.args,
            move |message| {
                let _ = output.send(message);
            },
        )?);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn language_write(data: String, app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(r) = remote(&app.state::<AppState>()) {
            r.client.call("language_write", json!({"data":data}))?;
            return Ok(());
        }
        let input = app
            .state::<AppState>()
            .language
            .lock()
            .map_err(|_| "Language lock failed")?
            .as_ref()
            .ok_or("Language server is not running")?
            .input();
        input.write(&data)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn stop_language(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(r) = remote(&app.state::<AppState>()) {
            if r.events.lock().unwrap().disconnected {
                r.events.lock().unwrap().language.take();
                return Ok(());
            }
            if let Err(error) = r.client.call("stop_language", json!({})) {
                if !r.events.lock().unwrap().disconnected {
                    return Err(error);
                }
            }
            r.events.lock().unwrap().language.take();
            return Ok(());
        }
        let old = app
            .state::<AppState>()
            .language
            .lock()
            .map_err(|_| "Language lock failed")?
            .take();
        if let Some(mut server) = old {
            server.stop()?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn config_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path().app_config_dir().map_err(|e| e.to_string())
}
fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}
/// Drafts and workflow history belong to one window; accounts, settings and checkpoints are shared.
pub(crate) fn window_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.try_state::<Slot>()
        .map(|slot| slot.directory().to_path_buf())
        .ok_or("Window storage is not ready.".into())
}
#[tauri::command]
async fn read_settings(app: tauri::AppHandle) -> Result<SettingsFile, String> {
    tauri::async_runtime::spawn_blocking(move || settings::read_settings(&config_dir(&app)?))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn write_settings(
    text: String,
    expected: String,
    app: tauri::AppHandle,
) -> Result<SettingsFile, String> {
    tauri::async_runtime::spawn_blocking(move || {
        settings::write_settings_checked(&config_dir(&app)?, &text, &expected)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn archive_terminal_checkpoints(reset:bool,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<String,String>{
    if window.label()!="main"{return Err("Main window only.".into());}
    let directory=data_dir(&app)?.join("terminal-checkpoints");
    if reset{return settings::archive(&directory,true).map(|path|path.unwrap_or_else(||"No checkpoint file remained.".into()));}
    let text=settings::read_recovery(&directory)?.text;
    let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let archive=directory.join(format!("recovery-{stamp}.json"));
    std::fs::create_dir_all(&directory).map_err(|e|e.to_string())?;
    use std::io::Write;
    let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&archive).map_err(|e|e.to_string())?;
    file.write_all(text.as_bytes()).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;
    if reset{settings::write_recovery(&directory,"[]")?;}
    Ok(archive.to_string_lossy().into_owned())
}
#[tauri::command]
async fn read_terminal_checkpoints(app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<Recovery,String>{
    if window.label()!="main"{return Err("Main window only.".into());}
    settings::read_recovery(&data_dir(&app)?.join("terminal-checkpoints"))
}
#[tauri::command]
async fn write_terminal_checkpoints(text:String,touched:Vec<u64>,removed:Vec<u64>,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<(),String>{
    if window.label()!="main"||text.len()>2*1024*1024{return Err("Terminal checkpoint exceeds its limit or window scope.".into());}
    tauri::async_runtime::spawn_blocking(move||windows::write_checkpoints(&data_dir(&app)?.join("terminal-checkpoints"),&text,&touched,&removed)).await.map_err(|e|e.to_string())?
}
#[tauri::command]
async fn terminal_tools_state(id:u64,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<Value,String>{
    if window.label()!="main"{return Err("Main window only.".into());}
    tauri::async_runtime::spawn_blocking(move||{let state=app.state::<AppState>();if let Some(r)=remote(&state){return r.client.call("terminal_tools_state",json!({"id":id}));}
    lean_ide::terminal_bridge::state(&data_dir(&app)?.join("terminal-sessions"),id,workspace(&state)?.root())}).await.map_err(|e|e.to_string())?
}
#[tauri::command]
async fn terminal_peer_authorize(id:u64,account_id:String,allow:bool,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<(),String>{
    if window.label()!="main"{return Err("Main window only.".into());}
    tauri::async_runtime::spawn_blocking(move||{let state=app.state::<AppState>();if let Some(r)=remote(&state){r.client.call("terminal_peer_authorize",json!({"id":id,"accountId":account_id,"allow":allow}))?;return Ok(());}
    lean_ide::terminal_bridge::authorize(&data_dir(&app)?.join("terminal-sessions"),id,workspace(&state)?.root(),&account_id,allow)}).await.map_err(|e|e.to_string())?
}

#[tauri::command]
async fn read_recovery(app: tauri::AppHandle) -> Result<Recovery, String> {
    tauri::async_runtime::spawn_blocking(move || settings::read_recovery(&window_dir(&app)?))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn write_recovery(text: String, app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || settings::write_recovery(&window_dir(&app)?, &text))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn archive_user_file(
    recovery: bool,
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let directory = if recovery {
            window_dir(&app)?
        } else {
            config_dir(&app)?
        };
        settings::archive(&directory, recovery)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Detach at once, so terminals of a reloaded page are unaffected, then stop on a worker.
fn cleanup(app: &tauri::AppHandle) {
    agent_commands::stop_all(app);
    app.state::<agent_commands::AgentState>().terminals.lock().unwrap().clear();app.state::<agent_commands::AgentState>().peer_refs.lock().unwrap().clear();agent_commands::refresh_uses(&app.clone());
    let state = app.state::<AppState>();
    if state.cleaning.swap(true, Ordering::AcqRel) {
        return;
    }
    // These locks protect only small slots. Never wait for language spawn or watcher teardown here.
    let remote = state.remote.lock().unwrap().take();
    let detached = state.sessions.detach_all();
    let app = app.clone();
    std::thread::spawn(move || {
        // Explicit stop breaks pending calls even when their Arc keeps the client alive.
        if let Some(remote) = remote {
            let _ = remote.client.stop();
        }
        detached.stop();
        let state = app.state::<AppState>();
        let _switch = state.switch.lock().unwrap();
        // An operation already inside the switch lock may have installed a resource after detachment.
        let late_remote = { state.remote.lock().unwrap().take() };
        if let Some(remote) = late_remote {
            let _ = remote.client.stop();
        }
        state.sessions.detach_all().stop();
        let watch = state.watch.lock().unwrap().take();
        let language = state.language.lock().unwrap().take();
        drop(watch);
        drop(language);
        state.cleaning.store(false, Ordering::Release);
    });
}

fn main() {
    if lean_ide::terminal_bridge::main_if_requested() { return; }
    if lean_ide::agent_process::worker_main_if_requested() { return; }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let base = app.path().app_data_dir()?;
            let slot = if std::env::args().any(|a| a == "--recover") {
                Slot::recover(&base)
            } else if requested_folder(std::env::args()).is_some_and(|p| !p.is_empty()) {
                Slot::acquire_clean(&base)
            } else {
                Slot::acquire(&base)
            }?;
            app.manage(slot);
            Ok(())
        })
        .manage(Startup(Mutex::new(requested_folder(std::env::args()))))
        .manage(AppState::default())
        .manage(agent_commands::AgentState::default())
        .manage(agent_commands::chat::ChatState::default())
        .invoke_handler(tauri::generate_handler![
            agent_commands::agent_accounts_list,
            agent_commands::agent_accounts_save,
            agent_commands::agent_accounts_delete,
            agent_commands::agent_secret_put,
            agent_commands::agent_runs_list,
            agent_commands::agent_run_get,
            agent_commands::agent_run_check,
            agent_commands::chat::chat_turn,
            agent_commands::chat::chat_stop,
            agent_commands::agent_run_start,
            agent_commands::agent_run_control,
            list_wsl_distributions,
            web_preview::open_local_preview,
            start_language,
            language_write,
            stop_language,
            windows_build_number,
            open_workspace,
            list_directory,
            read_file,
            read_document,
            save_file,
            git_changes,
            git_diff,
            git_stage,
            git_branch,
            git_compare,
            git_revert,
            close_workspace,
            open_window,
            startup_folder,
            abandoned_drafts,
            create_entry,
            rename_entry,
            trash_entry,
            search_workspace,
            read_image,
            watch_workspace,
            start_terminal,
            terminal_write,
            terminal_ack,
            terminal_resize,
            stop_terminal,
            archive_user_file,
            read_settings,
            write_settings,
            archive_terminal_checkpoints,
            read_terminal_checkpoints,
            write_terminal_checkpoints,
            terminal_tools_state,
            terminal_peer_authorize,
            read_recovery,
            write_recovery
        ])
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(preview) = window.app_handle().get_webview_window("site-preview") {
                    let _ = preview.destroy();
                }
                cleanup(window.app_handle());
            }
        })
        .on_page_load(|webview, payload| {
            if webview.label() == "main"
                && payload.event() == tauri::webview::PageLoadEvent::Started
            {
                cleanup(webview.app_handle());
            }
        })
        .run(tauri::generate_context!())
        .expect("Could not start Lean IDE");
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    #[test]
    fn disconnect_reports_root_once_releases_sessions_and_language() {
        use std::sync::atomic::AtomicUsize;
        let notices = Arc::new(AtomicUsize::new(0));
        let life_count = notices.clone();
        let language_count = notices.clone();
        let mut events = RemoteEvents {
            public_root: "wsl://archlinux/home/me/project".into(),
            ..Default::default()
        };
        events.terminals.insert(
            7,
            (
                Channel::new(|_| Ok(())),
                Channel::new(move |_| {
                    life_count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ),
        );
        events.language = Some(Channel::new(move |_| {
            language_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        events.starting.insert(7);
        events.cancelled.insert(7);
        let payload = events.disconnect("connection closed".into()).unwrap();
        assert_eq!(payload.root, "wsl://archlinux/home/me/project");
        assert_eq!(payload.message, "connection closed");
        assert!(
            events.terminals.is_empty()
                && events.starting.is_empty()
                && events.cancelled.is_empty()
        );
        assert!(events.language.is_none());
        assert_eq!(notices.load(Ordering::SeqCst), 2);
        assert!(events.disconnect("duplicate".into()).is_none());
        assert_eq!(notices.load(Ordering::SeqCst), 2);
    }
}
