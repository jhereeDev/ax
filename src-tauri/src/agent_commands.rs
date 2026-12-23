//! Main-window command boundary for account metadata and durable workflows.
use super::*;
#[path="chat_commands.rs"] pub mod chat;
use lean_ide::{agent_accounts::{Account,AccountList,Registry},agent_engine::{Engine,Run,RunState,Runtime,StartSpec,Workflow},agent_runtime::NativeRuntime};
#[derive(Default)]
pub struct AgentState { core:Mutex<Option<Arc<Core>>>, pub terminals:Mutex<HashMap<u64,String>>, pub peer_refs:Mutex<HashMap<u64,Vec<String>>>, pub failed_cleanup:Mutex<HashMap<u64,String>>, uses:Mutex<Option<lean_ide::windows::AccountUses>>, starting:Mutex<Vec<String>> }
/// Other AX windows are other processes, so each window holds a shared file lock per account it uses.
fn with_uses<T>(app:&tauri::AppHandle,f:impl FnOnce(&mut lean_ide::windows::AccountUses)->Result<T,String>)->Result<T,String>{let state=app.state::<AgentState>();let mut uses=state.uses.lock().map_err(|_|"Account use lock failed")?;if uses.is_none(){*uses=Some(lean_ide::windows::AccountUses::open(&app.path().app_data_dir().map_err(|e|e.to_string())?)?);}f(uses.as_mut().unwrap())}
/// Keeps a workflow's accounts held until the engine lists the run as active.
struct WorkflowHold {app:tauri::AppHandle,ids:Vec<String>}
impl Drop for WorkflowHold {fn drop(&mut self){let state=self.app.state::<AgentState>();let mut starting=state.starting.lock().unwrap();for id in &self.ids{if let Some(at)=starting.iter().position(|v|v==id){starting.swap_remove(at);}}drop(starting);drop(state);refresh_uses(&self.app);}}
fn hold_workflow(app:&tauri::AppHandle,workflow:&Workflow)->Result<WorkflowHold,String>{with_uses(app,|uses|{
 let ids:Vec<String>=workflow.steps.iter().flat_map(|s|std::iter::once(&s.account_id).chain(&s.fallback_account_ids)).cloned().collect();
 for id in &ids{uses.hold(id)?;}
 app.state::<AgentState>().starting.lock().unwrap().extend(ids.iter().cloned());Ok(WorkflowHold{app:app.clone(),ids})
})}
/// Let other windows edit accounts this one has stopped using.
pub fn refresh_uses(app:&tauri::AppHandle){if chat::active(app){return;}let _=with_uses(app,|uses|{let state=app.state::<AgentState>();let mut used:std::collections::HashSet<String>=state.terminals.lock().unwrap().values().cloned().collect();used.extend(state.peer_refs.lock().unwrap().values().flatten().cloned());used.extend(state.starting.lock().unwrap().iter().cloned());if let Some(core)=state.core.lock().unwrap().as_ref(){for run in core.engine.summaries(){if matches!(run.state,RunState::Preparing|RunState::Running|RunState::Pausing|RunState::Cancelling|RunState::Applying|RunState::Recovering|RunState::Deleting){for step in &run.workflow.steps{used.insert(step.account_id.clone());used.extend(step.fallback_account_ids.iter().cloned());}}}}uses.keep(&used);Ok(())});}
pub fn forget_peers(app:&tauri::AppHandle,id:u64){app.state::<AgentState>().peer_refs.lock().unwrap().remove(&id);refresh_uses(app);}
pub struct PeerReferences {app:tauri::AppHandle,id:u64,keep:bool}
impl PeerReferences {
 pub fn reserve(app:&tauri::AppHandle,id:u64,peers:&[Account])->Result<Self,String> {
  // Recorded under the same lock that refresh_uses takes, so a new hold is never dropped as unused.
  with_uses(app,|uses|{for peer in peers{uses.hold(&peer.id)?;}
  app.state::<AgentState>().peer_refs.lock().unwrap().insert(id,peers.iter().map(|p|p.id.clone()).collect());Ok(())})?;
  Ok(Self{app:app.clone(),id,keep:false})
 }
 pub fn retain(&mut self){self.keep=true;}
}
impl Drop for PeerReferences {fn drop(&mut self){if !self.keep{forget_peers(&self.app,self.id);}}}
pub struct AccountLease {app:tauri::AppHandle,id:u64,account:String,keep:bool}
impl AccountLease {
 pub fn reserve(app:&tauri::AppHandle,id:u64,account:&str)->Result<Self,String>{
  with_uses(app,|uses|{let state=app.state::<AgentState>();let mut slots=state.terminals.lock().unwrap();
  if slots.contains_key(&id){return Err("Terminal ID is already reserved.".into());}
  if slots.values().any(|a|a==account){return Err("This account already has a terminal. Choose another account to run side by side.".into());}
  uses.hold(account)?;slots.insert(id,account.into());Ok(Self{app:app.clone(),id,account:account.into(),keep:false})})
 }
 pub fn retain(&mut self){self.keep=true;}
}
impl Drop for AccountLease {fn drop(&mut self){if !self.keep{let state=self.app.state::<AgentState>();let mut slots=state.terminals.lock().unwrap();if slots.get(&self.id)==Some(&self.account){slots.remove(&self.id);}}}}
pub struct Core { pub registry:Arc<Registry>, pub engine:Engine, directory:PathBuf, own:PathBuf }
pub fn core(app:&tauri::AppHandle)->Result<Arc<Core>,String>{
 let state=app.state::<AgentState>();let mut slot=state.core.lock().map_err(|_|"Account storage lock failed")?;
 if let Some(core)=slot.as_ref(){return Ok(core.clone());}
 let directory=app.path().app_data_dir().map_err(|e|e.to_string())?.join("orchestration");
 // Opening workflow history marks unfinished runs as interrupted, so windows must not share it.
 let own=super::window_dir(app)?.join("orchestration");
 let core=Arc::new(Core{registry:Arc::new(Registry::open(directory.join("accounts"))?),engine:Engine::open(own.join("history"))?,directory,own});*slot=Some(core.clone());Ok(core)
}
fn main_only(window:&tauri::WebviewWindow)->Result<(),String>{if window.label()=="main"{Ok(())}else{Err("Account and workflow commands belong to the main window.".into())}}
pub fn active(app:&tauri::AppHandle)->bool {chat::active(app)||workflows_active(app)}
fn workflows_active(app:&tauri::AppHandle)->bool {app.state::<AgentState>().core.lock().unwrap().as_ref().is_some_and(|c|c.engine.summaries().iter().any(|r|matches!(r.state,RunState::Preparing|RunState::Running|RunState::Pausing|RunState::Cancelling|RunState::Applying|RunState::Recovering|RunState::Deleting)))}
pub fn stop_all(app:&tauri::AppHandle){chat::stop(app,None);if let Some(core)=app.state::<AgentState>().core.lock().unwrap().as_ref(){if let Err(error)=core.engine.stop_active(){eprintln!("Could not persist stopped workflows: {error}");}}}
fn root(app:&tauri::AppHandle)->Result<String,String>{let state=app.state::<AppState>();if let Some(remote)=super::remote(&state){Ok(remote.public.clone())}else{Ok(super::workspace(&state)?.root().to_string_lossy().into_owned())}}
fn no_terminal_conflict(app:&tauri::AppHandle,spec:&StartSpec)->Result<(),String>{let state=app.state::<AgentState>();let terminals=state.terminals.lock().unwrap();if spec.workflow.steps.iter().any(|s|terminals.values().any(|id|id==&s.account_id||s.fallback_account_ids.contains(id))){return Err("An account in this workflow is open in a terminal. Stop that terminal before running its workflow.".into());}Ok(())}
fn runtime(app:&tauri::AppHandle,core:&Core,spec:&StartSpec)->Result<Arc<dyn Runtime>,String>{
 if let Some((distro,_))=wsl::parse_public_root(&spec.workspace){
  let helper=std::fs::read(app.path().resource_dir().map_err(|e|e.to_string())?.join("lean-ide-bridge")).map_err(|e|format!("WSL helper unavailable: {e}"))?;
  let client=wsl::Client::launch(&distro,&helper,|_|{})?;
  Ok(Arc::new(lean_ide::agent_runtime::WslRuntime::new(core.registry.clone(),core.own.join("runs"),spec,client)?))
 }else{Ok(Arc::new(NativeRuntime::new(core.registry.clone(),core.own.join("runs"),spec)?))}
}

fn saved_runtime(app:&tauri::AppHandle,core:&Core,spec:&StartSpec)->Result<Arc<dyn Runtime>,String>{Ok(if let Some((distro,_))=wsl::parse_public_root(&spec.workspace){let helper=std::fs::read(app.path().resource_dir().map_err(|e|e.to_string())?.join("lean-ide-bridge")).map_err(|e|e.to_string())?;let client=wsl::Client::launch(&distro,&helper,|_|{})?;Arc::new(lean_ide::agent_runtime::WslRuntime::for_recovery(core.registry.clone(),core.own.join("runs"),&spec,client)?)}else{Arc::new(NativeRuntime::for_recovery(core.registry.clone(),core.own.join("runs"))?)})}
#[tauri::command]
pub async fn agent_run_check(id:String,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<Vec<String>,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||{
 let core=core(&app)?;let state=app.state::<AppState>();let _switch=state.switch.lock().unwrap();let run=core.engine.get(&id)?;
 if root(&app)?!=run.workspace{return Err("Open this run's original workspace to check Apply.".into());}
 let hash=run.review_hash.as_deref().ok_or("Review is not ready.")?;
 let spec=StartSpec{workspace:run.workspace.clone(),task:run.task.clone(),workflow:run.workflow.clone()};saved_runtime(&app,&core,&spec)?.preflight_apply(&run,hash)
 }).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_accounts_list(app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<AccountList,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||core(&app)?.registry.list()).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_accounts_save(mut account:Account,revision:u64,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<AccountList,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||{
 let state=app.state::<AppState>();let _switch=state.switch.lock().unwrap();
 let core=core(&app)?;
 if app.state::<AgentState>().terminals.lock().unwrap().values().any(|id|id==&account.id)||app.state::<AgentState>().peer_refs.lock().unwrap().values().any(|ids|ids.contains(&account.id)){return Err("Close AI terminals that reference this peer before editing its account.".into());}
 if account.auth_mode=="cli-isolated"&&account.runtime=="native"&&account.config_dir.as_ref().is_none_or(|v|v.trim().is_empty()) {
  if account.id.is_empty()||!account.id.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_'){return Err("Use letters, digits, - or _ in the account ID.".into());}
  account.config_dir=Some(core.directory.join("profiles").join(&account.id).to_string_lossy().into_owned());
 }
 let _change=with_uses(&app,|uses|uses.change(&account.id))?;core.registry.save(account,revision)
 }).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_accounts_delete(id:String,revision:u64,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<AccountList,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||{let state=app.state::<AppState>();let _switch=state.switch.lock().unwrap();if active(&app)||app.state::<AgentState>().peer_refs.lock().unwrap().values().any(|ids|ids.contains(&id))||app.state::<AgentState>().terminals.lock().unwrap().values().any(|v|v==&id){return Err("Stop account sessions before deleting an account.".into());}let _change=with_uses(&app,|uses|uses.change(&id))?;core(&app)?.registry.delete(&id,revision)}).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_secret_put(id:String,secret:String,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<(),String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||core(&app)?.registry.put_secret(&id,&secret)).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_runs_list(app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<Vec<Run>,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||Ok(core(&app)?.engine.summaries())).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_run_get(id:String,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<Run,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||core(&app)?.engine.get(&id)).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_run_start(task:String,workflow:Workflow,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<Run,String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||{
 let state=app.state::<AppState>();let _switch=state.switch.lock().unwrap();if chat::active(&app){return Err("Wait for chat to finish.".into());}if state.cleaning.load(Ordering::Acquire){return Err("Workspace is closing.".into());}
 let spec=StartSpec{workspace:root(&app)?,task,workflow};no_terminal_conflict(&app,&spec)?;let core=core(&app)?;let _hold=hold_workflow(&app,&spec.workflow)?;let runtime=runtime(&app,&core,&spec)?;core.engine.start(spec,runtime)
 }).await.map_err(|e|e.to_string())?}
#[tauri::command]
pub async fn agent_run_control(id:String,action:String,account_id:Option<String>,allow_paid:Option<bool>,review_hash:Option<String>,app:tauri::AppHandle,window:tauri::WebviewWindow)->Result<(),String>{main_only(&window)?;tauri::async_runtime::spawn_blocking(move||{
 let core=core(&app)?;
 match action.as_str(){"pause"=>core.engine.pause(&id),"cancel"=>core.engine.cancel(&id),"reject"=>core.engine.reject(&id),"resume"|"approve"|"recover"|"revise"|"reviewAnyway"|"continueFindings"|"useFallback"|"reviewAgain"|"delete"=>{
 let state=app.state::<AppState>();let _switch=state.switch.lock().unwrap();if chat::active(&app){return Err("Wait for chat to finish.".into());}if state.cleaning.load(Ordering::Acquire){return Err("Workspace is closing.".into());}
 let run=core.engine.get(&id)?;if action!="delete" && root(&app)?!=run.workspace{return Err("Open this run's original workspace before resuming or applying.".into());}
 let mut _hold=None;let spec=StartSpec{workspace:run.workspace.clone(),task:run.task.clone(),workflow:run.workflow.clone()};if matches!(action.as_str(),"resume"|"revise"|"continueFindings"|"useFallback"|"reviewAgain"){no_terminal_conflict(&app,&spec)?;_hold=Some(hold_workflow(&app,&spec.workflow)?);}
 if action=="reviewAnyway"{return core.engine.review_anyway(&id).map(|_|());}
 let runtime:Arc<dyn Runtime>=if action=="recover"||action=="delete"||action=="approve" {
  saved_runtime(&app,&core,&spec)?
 }else{runtime(&app,&core,&spec)?};
 if action=="useFallback"{core.engine.use_fallback(&id,account_id.as_deref().ok_or("Choose an account.")?,allow_paid.unwrap_or(false),runtime).map(|_|())}else if action=="delete"{core.engine.delete(&id,runtime)}else if action=="continueFindings"{core.engine.continue_after_findings(&id,runtime).map(|_|())}else if action=="reviewAgain"{core.engine.review_again(&id,runtime).map(|_|())}else if action=="revise"{core.engine.send_findings_back(&id,runtime).map(|_|())}else if action=="recover"{core.engine.recover(&id,runtime).map(|_|())}else if action=="resume"{core.engine.resume(&id,runtime).map(|_|())}else{core.engine.approve(&id,review_hash.as_deref().ok_or("Review these changes before applying.")?,runtime).map(|_|())}
 },_=>Err("Unknown workflow action.".into())}
 }).await.map_err(|e|e.to_string())?}
/// Resolved by the native registry; webviews never supply executable paths or environment maps.
pub fn terminal_account(app:&tauri::AppHandle,id:&str,runtime:&str)->Result<Account,String>{
 let core=core(app)?;if core.engine.summaries().iter().any(|r|matches!(r.state,RunState::Preparing|RunState::Running|RunState::Pausing|RunState::Cancelling|RunState::Applying|RunState::Recovering|RunState::Deleting)&&r.workflow.steps.iter().any(|s|s.account_id==id||s.fallback_account_ids.iter().any(|a|a==id))){return Err("This account is in an active workflow. Pause or stop it before opening a terminal.".into());}
 let account=core.registry.list()?.accounts.into_iter().find(|a|a.account.id==id).ok_or("Account not found.")?.account;
 if !["codex","claude"].contains(&account.provider.as_str())||account.runtime!=runtime{return Err("Choose a CLI account for this workspace's runtime.".into());}Ok(account)
}
pub fn native_terminal(account:&Account,workspace:&std::path::Path,login:bool)->Result<(Vec<String>,std::collections::BTreeMap<String,String>),String>{
 if account.auth_mode=="cli-isolated"&&login {
  let path=PathBuf::from(account.config_dir.as_ref().ok_or("Account needs a configuration folder.")?);
  // Check the nearest existing ancestor before creating only this explicitly selected profile.
  let mut ancestor=path.as_path();while !ancestor.exists(){ancestor=ancestor.parent().ok_or("Invalid configuration path.")?;}
  let base=std::fs::canonicalize(ancestor).map_err(|e|e.to_string())?;let ws=std::fs::canonicalize(workspace).map_err(|e|e.to_string())?;
  if base.starts_with(ws){return Err("Account configuration must be outside the project.".into());}
  std::fs::create_dir_all(&path).map_err(|e|e.to_string())?;
  #[cfg(unix)] {use std::os::unix::fs::PermissionsExt;std::fs::set_permissions(&path,std::fs::Permissions::from_mode(0o700)).map_err(|e|e.to_string())?;}
 }
 let mut request=lean_ide::agent_cli::build_request(account,workspace,"",true,60)?;
 let args=if login{if account.provider=="claude"{vec!["auth".into(),"login".into()]}else{vec!["login".into()]}}else if account.model.is_empty(){vec![]}else{vec!["--model".into(),account.model.clone()]};
 let workspace=std::fs::canonicalize(workspace).map_err(|e|e.to_string())?;
 if let Some(path)=request.env.iter().find(|(k,_)|k.eq_ignore_ascii_case("PATH")).map(|(_,v)|v.clone()){
  request.env.retain(|k,_|!k.eq_ignore_ascii_case("PATH"));request.env.insert("PATH".into(),lean_ide::agent_runtime::trusted_path(&path,&workspace,&workspace)?);
 }
 request.env.insert("AX_RESOLVED_CLI".into(),dunce::simplified(&request.program).to_string_lossy().into_owned());
 Ok((args,request.env))
}
