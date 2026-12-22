//! One account per attempt. Only an explicit chat request can start an agent.
use super::*;
use lean_ide::agent_runtime::{self, ChatAnswer, ChatTurn, WslRuntime};

#[derive(Default)]
pub struct ChatState(Mutex<Option<(String, Arc<AtomicBool>)>>);
pub fn active(app: &tauri::AppHandle) -> bool {
    app.state::<ChatState>().0.lock().unwrap().is_some()
}
pub fn stop(app: &tauri::AppHandle, id: Option<&str>) -> bool {
    if let Some((running, cancel)) = &*app.state::<ChatState>().0.lock().unwrap() {
        if id.is_none_or(|id| id == running) {
            cancel.store(true, Ordering::Release);
            return true;
        }
    }
    false
}
struct Slot(tauri::AppHandle);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.state::<ChatState>().0.lock().unwrap().take();
    }
}
#[tauri::command]
pub fn chat_stop(
    id: String,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<bool, String> {
    main_only(&window)?;
    Ok(stop(&app, Some(&id)))
}
#[tauri::command]
pub async fn chat_turn(
    id: String,
    workspace: String,
    account_id: String,
    revision: u64,
    turn: ChatTurn,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<ChatAnswer, String> {
    main_only(&window)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let slot = {
        let state = app.state::<ChatState>();
        let mut current = state.0.lock().unwrap();
        if current.is_some() {
            return Err("Wait for the current message to finish.".into());
        }
        *current = Some((id, cancel.clone()));
        Slot(app.clone())
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _slot = slot;
        let state = app.state::<AppState>();
        let lock = state.switch.lock().unwrap();
        if state.cleaning.load(Ordering::Acquire)
            || root(&app)? != workspace
            || cancel.load(Ordering::Acquire)
        {
            return Err("Workspace changed or chat stopped.".into());
        }
        let core = core(&app)?;
        if workflows_active(&app) {
            return Err("Stop the running workflow before chatting.".into());
        }
        let remote = wsl::parse_public_root(&workspace);
        let runtime = remote
            .as_ref()
            .map(|(d, _)| format!("wsl:{d}"))
            .unwrap_or_else(|| "native".into());
        let account = terminal_account(&app, &account_id, &runtime)?;
        if core.registry.list()?.revision != revision {
            return Err("Accounts changed. Review the accounts and retry.".into());
        }
        let _lease = AccountLease::reserve(&app, u64::MAX, &account_id)?;
        drop(lock);
        if let Some((distro, _)) = remote {
            // Chat can be the first agent action in a fresh application profile.
            // Recovery remains strict about missing storage for existing workflows.
            let directory = core.directory.join("runs");
            std::fs::create_dir_all(&directory)
                .map_err(|e| format!("Could not create chat run storage: {e}"))?;
            let helper = std::fs::read(
                app.path()
                    .resource_dir()
                    .map_err(|e| e.to_string())?
                    .join("lean-ide-bridge"),
            )
            .map_err(|e| e.to_string())?;
            if cancel.load(Ordering::Acquire) {
                return Err("Chat stopped.".into());
            }
            let client = wsl::Client::launch(&distro, &helper, |_| {})?;
            let spec = StartSpec {
                workspace,
                task: String::new(),
                workflow: Workflow {
                    id: String::new(),
                    name: String::new(),
                    steps: vec![],
                },
            };
            let runtime = WslRuntime::for_recovery(
                core.registry.clone(),
                directory,
                &spec,
                client,
            )?;
            runtime.chat_turn(&account, turn, cancel)
        } else {
            agent_runtime::chat_turn(&account, std::path::Path::new(&workspace), turn, cancel)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}
