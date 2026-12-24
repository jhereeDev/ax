import {createChat} from './chat';
import {invoke} from '@tauri-apps/api/core';
import {createDialog,attachSuggestions} from './ui';
type Account={id:string;name:string;provider:string;model:string;authMode:string;endpoint?:string;envKey?:string;configDir?:string;runtime:string;hasSecret?:boolean};
type Step={fallbackAccountIds?:string[];id:string;name:string;accountId:string;instructions:string;write:boolean;timeoutSeconds:number;maxTurns:number;maxOutputTokens:number};
type Workflow={id:string;name:string;steps:Step[]};
type Run={accountProgress?:{pendingReason?:string;pendingAccountId?:string;selectedAccountId:string;exhaustedAccountIds:string[]};id:string;task:string;state:string;currentStep:number;workflow:Workflow;events:{kind:string;message:string}[];outputs?:{stepId:string;text:string;inputTokens?:number;outputTokens?:number}[];changes:{path:string;kind:string;before?:string;after?:string;binary?:boolean;before_mode?:number;after_mode?:number}[];reviewHash?:string;reviewRound?:number;warnings?:string[];recoveryConflicts?:string[];omissions?:{path:string;reason:string}[];snapshot?:{omissions?:unknown}};
type Hooks={workspace:()=>string;ready:()=>boolean;onApplied:()=>Promise<void>;openTerminal:(accountId:string,login?:boolean)=>void;notice:(message:unknown,error?:boolean)=>void};
const active=(r:Run)=>['preparing','running','pausing','cancelling','applying','recovering','deleting'].includes(r.state);
const stateLabels:Record<string,string>={accountRequired:'Choose an account',preparing:'Preparing workspace',running:'Running',pausing:'Pausing after role',paused:'Paused',cancelling:'Stopping',cancelled:'Stopped',interrupted:'Interrupted',failed:'Failed',reviewFailed:'Review needs attention',awaitingApproval:'Ready for your review',applying:'Applying changes',recoveryRequired:'Recovery needed',recovering:'Recovering',applied:'Applied',rejected:'Rejected',deleting:'Deleting',deletionIncomplete:'Deletion incomplete'};
export function createAgentsView(host:HTMLElement,hooks:Hooks){
 const root=document.createElement('section');root.className='agents-view';root.hidden=true;host.append(root);
 let defaultAccountsPending=true;let lastRender='';let visible=false,destroyed=false,busy=false,polling=false,timer=0,revision=0,accounts:Account[]=[],runs:Run[]=[];
 const reviewCleanups=new Set<()=>void>();let reviewRequest=0;
 const dialogs=new Set<ReturnType<typeof createDialog>>();
 const title=document.createElement('h2');title.textContent='Agent workflows';root.append(title);
 const lead=document.createElement('p');lead.className='agents-lead';lead.textContent='Give one task to a chain of AIs. They work on a private copy, and nothing reaches your project until you approve it.';root.append(lead);
 const location=document.createElement('p');location.className='agents-location';root.append(location);
 const resumeChat=button(root,'Return to chat',()=>{root.hidden=true;chat.show();host.scrollTop=0;});
 resumeChat.hidden=true;
 const chat=createChat(host,hooks,()=>{root.hidden=false;resumeChat.hidden=!chat.exists();host.scrollTop=0;});
 const accountArea=document.createElement('section');accountArea.className='agents-accounts';root.append(accountArea);
 const accountList=document.createElement('div');accountArea.append(accountList);
 function button(parent:HTMLElement,text:string,action:()=>void|Promise<void>,id?:string){const b=document.createElement('button');b.type='button';b.className='ax-button';b.textContent=text;if(id)b.id=id;b.onclick=()=>void Promise.resolve(action()).catch(e=>hooks.notice(e,true));parent.append(b);return b;}
 function field(parent:HTMLElement,label:string,value='',type='text'){const holder=document.createElement('label');holder.className='ax-field';holder.append(document.createTextNode(label));const input=document.createElement('input');input.type=type;input.setAttribute('aria-label',label);input.value=value;holder.append(input);parent.append(holder);return input;}
 function select(parent:HTMLElement,label:string,values:string[],value:string){const holder=document.createElement('label');holder.className='ax-field';holder.append(document.createTextNode(label));const input=document.createElement('select');input.setAttribute('aria-label',label);for(const v of values){const option=document.createElement('option');option.value=option.textContent=v;input.append(option);}input.value=value;holder.append(input);parent.append(holder);return input;}
 function accountForm(old?:Account){
  const body=document.createElement('div');const id=field(body,'Account ID',old?.id??'');id.disabled=!!old;const name=field(body,'Account name',old?.name??'');const provider=select(body,'Provider',['codex','claude','openai','anthropic','openai-compatible'],old?.provider??'codex');const projectDistro=/^wsl:\/\/([^/]+)/.exec(hooks.workspace())?.[1];const runtime=field(body,'Runtime',old?.runtime??(projectDistro?'wsl:'+projectDistro:'native'));runtime.placeholder='native or wsl:Ubuntu-22.04';const auth=select(body,'Authentication',['cli-current','cli-isolated','api-key','env'],old?.authMode??'cli-isolated');const model=field(body,'Model',old?.model??'');const endpoint=field(body,'API endpoint',old?.endpoint??'');const env=field(body,'Environment variable',old?.envKey??'');const config=field(body,'CLI configuration folder',old?.configDir??'');const secret=field(body,'API key (leave blank to keep existing)', '', 'password');secret.autocomplete='off';const runtimeSuggestions=attachSuggestions(runtime,[...new Set(['native',...(projectDistro?['wsl:'+projectDistro]:[]),...accounts.map(a=>a.runtime)])]);let modelSuggestions:ReturnType<typeof attachSuggestions>|undefined;
  const hint=document.createElement('p');hint.className='agents-login-help';body.append(hint);
  const update=()=>{modelSuggestions?.destroy();modelSuggestions=attachSuggestions(model,[...new Set(accounts.filter(a=>a.provider===provider.value&&a.model).map(a=>a.model))]);const cli=provider.value==='codex'||provider.value==='claude';for(const o of auth.options)o.disabled=cli?!o.value.startsWith('cli-'):o.value.startsWith('cli-');if(auth.selectedOptions[0]?.disabled)auth.value=cli?'cli-isolated':'api-key';endpoint.parentElement!.hidden=cli;config.parentElement!.hidden=!cli||auth.value!=='cli-isolated';secret.parentElement!.hidden=cli||auth.value!=='api-key';env.parentElement!.hidden=cli||auth.value!=='env';hint.textContent=cli?`Authentication stays in ${provider.value}. Save this account, then choose Sign in to launch ${provider.value==='codex'?'codex login':'claude auth login'}. For an isolated account the terminal must use the selected configuration folder; TX does not copy existing logins.`:'API calls may incur provider charges. Keys are sent to the native vault, never stored in this form or workflow history.';};provider.onchange=update;auth.onchange=update;update();
  let expected=revision;const dialog=createDialog({title:old?'Edit account':'Add account',body,onClose:()=>{secret.value='';runtimeSuggestions.destroy();modelSuggestions?.destroy();dialog.destroy();dialogs.delete(dialog);},actions:[{id:'agents-account-cancel',label:'Cancel',cancel:true},{id:'agents-account-save',label:'Save account',variant:'primary',run:async()=>{
   const cli=['codex','claude'].includes(provider.value);const account:Account={id:id.value.trim(),name:name.value.trim(),provider:provider.value,model:model.value.trim(),runtime:runtime.value.trim(),authMode:auth.value};if(cli&&auth.value==='cli-isolated')account.configDir=config.value.trim();if(!cli){if(endpoint.value.trim())account.endpoint=endpoint.value.trim();if(auth.value==='env')account.envKey=env.value.trim();}
   await invoke('agent_accounts_save',{account,revision:expected});const key=secret.value;secret.value='';await refresh();expected=revision;try{if(key&&auth.value==='api-key')await invoke('agent_secret_put',{id:account.id,secret:key});}finally{await refresh();expected=revision;}
  }}]});dialogs.add(dialog);dialog.open(name);
 }
 button(accountArea,'Add account',()=>accountForm(),'agents-add-account');
 const taskLabel=document.createElement('label');taskLabel.className='ax-field';taskLabel.textContent='Task';const task=document.createElement('textarea');task.id='agents-task';task.rows=3;task.placeholder='What should your AIs build, fix or check?';taskLabel.classList.add('agents-task');taskLabel.append(task);root.append(taskLabel);
 const workflow:Workflow={id:'implement-review',name:'Implement → Review → Human approval',steps:[{id:'implement',name:'Implement',accountId:'',instructions:'Implement the requested change and report validation.',write:true,timeoutSeconds:600,maxTurns:12,maxOutputTokens:4096},{id:'review',name:'Review',accountId:'',instructions:'Review the changes read-only. Report concrete defects and verification gaps.',write:false,timeoutSeconds:600,maxTurns:8,maxOutputTokens:4096}]};
 const templateBar=document.createElement('div');templateBar.className='agents-templates';root.append(templateBar);
 const templateName=field(templateBar,'Workflow name',workflow.name);
 const templateSelect=select(templateBar,'Saved workflows',[''], '');templateSelect.options[0].textContent='Choose a saved workflow';
 const templates=()=>{try{const raw=localStorage.getItem('ax-workflows-v1')??'[]';if(raw.length>65536)return [];const values=JSON.parse(raw);return Array.isArray(values)?values.filter((v:Workflow)=>typeof v.name==='string'&&Array.isArray(v.steps)&&v.steps.length>0&&v.steps.length<=12):[];}catch{return [];}};
 const refreshTemplates=()=>{templateSelect.replaceChildren();const blank=document.createElement('option');blank.value='';blank.textContent='Choose a saved workflow';templateSelect.append(blank);for(const value of templates()){const option=document.createElement('option');option.value=option.textContent=value.name;templateSelect.append(option);}};
 templateSelect.onchange=()=>{const selected=templates().find((v:Workflow)=>v.name===templateSelect.value);if(selected){defaultAccountsPending=false;workflow.name=selected.name;workflow.steps=structuredClone(selected.steps);templateName.value=workflow.name;renderSteps();}};
 templateName.oninput=()=>workflow.name=templateName.value;
 button(templateBar,'Save workflow',()=>{if(!workflow.name.trim())throw Error('Name this workflow before saving.');const values=templates().filter((v:Workflow)=>v.name!==workflow.name);values.unshift(structuredClone(workflow));const text=JSON.stringify(values.slice(0,12));if(text.length>65536)throw Error('Saved workflows exceed 64 KiB. Shorten the instructions.');localStorage.setItem('ax-workflows-v1',text);refreshTemplates();templateSelect.value=workflow.name;hooks.notice('Workflow saved on this device.');},'agents-save-workflow');refreshTemplates();
 const steps=document.createElement('section');steps.className='agents-steps';root.append(steps);
 function describe(id:string){
  const a=accounts.find(a=>a.id===id);
  return a? a.name+' · '+a.provider+' ('+id+')' : id+' (unavailable)';
 }
 function backupControls(card:HTMLElement,step:Step){
  const ids=step.fallbackAccountIds??[];
  const group=document.createElement('details');group.className='agents-backups';
  const summary=document.createElement('summary');
  summary.textContent='Backup accounts ('+ids.length+')';
  group.append(summary);
  card.append(group);
  const runtime=accounts.find(a=>a.id===step.accountId)?.runtime;
  const choices=accounts.filter(a=>a.runtime===runtime&&a.id!==step.accountId&&!ids.includes(a.id));
  const redraw=()=>{group.remove();backupControls(card,step);const next=card.querySelector<HTMLDetailsElement>('.agents-backups')!;next.open=true;next.querySelector('summary')!.focus();};
  ids.forEach((id,i)=>{
   const row=document.createElement('div');
   row.append((i+1)+'. '+describe(id)+' ');
   group.append(row);
   button(row,'Earlier',()=>{[ids[i],ids[i-1]]=[ids[i-1],ids[i]];redraw();}).disabled=i===0;
   button(row,'Remove backup',()=>{ids.splice(i,1);redraw();});
  });
  const add=select(group,'Add backup',['',...choices.map(a=>a.id)],'');
  add.options[0].textContent=choices.length?'Choose account':'No more accounts for this runtime';
  for(const o of add.options)if(o.value)o.textContent=describe(o.value);
  add.disabled=!choices.length||ids.length>=8;
  add.onchange=()=>{if(add.value){step.fallbackAccountIds=[...ids,add.value];redraw();}};
 }
 function renderSteps(){steps.replaceChildren();workflow.steps.forEach((step,index)=>{const card=document.createElement('div');card.className='agents-step';card.dataset.provider=accounts.find(a=>a.id===step.accountId)?.provider??'';const name=field(card,'Role name',step.name);name.oninput=()=>step.name=name.value;const account=select(card,'Account',['',...accounts.map(a=>a.id)],step.accountId);for(const option of account.options){const a=accounts.find(a=>a.id===option.value);if(a)option.textContent=`${a.name} · ${a.provider}`;else option.textContent='Choose account';}account.onchange=()=>{step.accountId=account.value;step.fallbackAccountIds=[];renderSteps();};const more=document.createElement('details');more.className='agents-step-more';const moreTitle=document.createElement('summary');moreTitle.textContent='Instructions and order';more.append(moreTitle);const instructions=field(more,'Instructions',step.instructions);instructions.oninput=()=>step.instructions=instructions.value;const access=select(card,'Access',['read-only','write'],step.write?'write':'read-only');for(const o of access.options)o.textContent=o.value==='write'?'Can edit files':'Read only';access.onchange=()=>step.write=access.value==='write';button(more,'Move up',()=>{if(index){[workflow.steps[index-1],workflow.steps[index]]=[step,workflow.steps[index-1]];renderSteps();}}).disabled=index===0;button(more,'Remove role',()=>{workflow.steps.splice(index,1);renderSteps();}).disabled=workflow.steps.length===1;card.append(more);backupControls(card,step);steps.append(card);});}
 button(root,'Add role',()=>{if(workflow.steps.length>=8)return;workflow.steps.push({id:'role-'+Date.now(),name:'New role',accountId:'',instructions:'',write:false,timeoutSeconds:600,maxTurns:8,maxOutputTokens:4096});renderSteps();},'agents-add-role');
 const noteBox=document.createElement('details');noteBox.className='agents-note';const noteTitle=document.createElement('summary');noteTitle.textContent='How runs, backups and billing work';noteBox.append(noteTitle);root.append(noteBox);
 const note=document.createElement('p');note.textContent='Roles run in order in an isolated workspace. Changes require your explicit review and approval before applying. After a quota error, TX tries your backups in order on the same isolated files. Only confirmed subscription logins switch automatically. Extra usage may cost money. Paid or unknown billing needs approval.';noteBox.append(note);
 const start=button(root,'Start workflow',async()=>{if(busy)return;if(!hooks.ready()||!hooks.workspace()){hooks.notice('Open a workspace and finish pending editor operations before starting a workflow.',true);return;}if(!task.value.trim()||workflow.steps.some(s=>!s.accountId)){hooks.notice('Enter a task and choose an account for every role.',true);return;}const plan=structuredClone(workflow);
 const request={task:task.value,workflow:plan};
 const expected=revision,workspace=hooks.workspace();
 const launch=async()=>{
  if(busy||!hooks.ready()||workspace!==hooks.workspace()||expected!==revision)throw Error('Workspace or accounts changed. Review the workflow again.');
  busy=true;start.disabled=true;try{await invoke('agent_run_start',request);await refresh();}finally{busy=false;start.disabled=!hooks.ready();}
 };
 const backups=plan.steps.flatMap(s=>(s.fallbackAccountIds??[]).map(id=>s.name+' → '+describe(id)));
 if(!backups.length)return launch();
 const body=document.createElement('div');
 const warning=document.createElement('p');
 warning.textContent='These backups can receive your task and isolated files. After a quota or rate limit, TX can switch automatically to a subscription login. Extra usage may cost money. API or unknown billing requires a separate decision.';
 body.append(warning);
 for(const label of backups){const row=document.createElement('p');row.textContent=label;body.append(row);}
 const dialog=createDialog({title:'Allow backups for this run?',body,actions:[
  {id:'agents-backups-cancel',label:'Cancel',cancel:true},
  {id:'agents-backups-start',label:'Allow backups and start',run:launch}
 ],onClose:()=>{dialog.destroy();dialogs.delete(dialog);}});
 dialogs.add(dialog);dialog.open();
 },'agents-start');
 const history=document.createElement('section');history.className='agents-history';root.append(history);
 // Read top to bottom: the task, who does it, start, past runs, then setup.
 const chain=document.createElement('div');chain.className='agents-chain';const addRole=root.querySelector<HTMLElement>('#agents-add-role')!;chain.append(steps,addRole);
 const run=document.createElement('div');run.className='agents-run-bar';run.append(start,noteBox);
 const saved=document.createElement('details');saved.className='agents-saved';const savedTitle=document.createElement('summary');savedTitle.textContent='Workflow name and templates';saved.append(savedTitle,templateBar);
 const setup=document.createElement('h3');setup.textContent='Accounts';accountArea.prepend(setup);
 root.append(taskLabel,chain,saved,run,history,accountArea);
 async function control(run:Run,action:string,decision?:{accountId:string;allowPaid:boolean}){if(busy)return;if((action==='useFallback'||action==='approve'||action==='resume'||action==='recover'||action==='revise'||action==='reviewAnyway'||action==='continueFindings'||action==='reviewAgain')&&!hooks.ready())throw Error('Save or close modified files and wait for workspace operations before continuing.');busy=true;try{await invoke('agent_run_control',{id:run.id,action,...decision,reviewHash:action==='approve'?run.reviewHash:undefined});if(action==='approve'){await hooks.onApplied();const updated=await invoke<Run>('agent_run_get',{id:run.id});if(updated.warnings?.length)hooks.notice(updated.warnings.join('\n'),true);}await refresh();}finally{busy=false;}}
 async function showRun(summaryRun:Run){
  const request=++reviewRequest;const run=await invoke<Run>('agent_run_get',{id:summaryRun.id});if(destroyed||request!==reviewRequest)return;
  const body=document.createElement('div');const state=document.createElement('p');state.textContent=`${run.task} · ${stateLabels[run.state]??run.state}`;body.append(state);
  const outputSection=document.createElement('section');const outputHeading=document.createElement('h3');outputHeading.textContent='Agent results';outputSection.append(outputHeading);
  const outputs=[...(run.outputs??[])].sort((a,b)=>Number(/review/i.test(b.stepId))-Number(/review/i.test(a.stepId)));
  for(const output of outputs){const heading=document.createElement('h4');heading.textContent=output.stepId;const pre=document.createElement('pre');pre.textContent=output.text;outputSection.append(heading,pre);}body.append(outputSection);
  const omissions=run.omissions?.length?run.omissions:run.snapshot?.omissions;if(omissions){const heading=document.createElement('h3');heading.textContent='Excluded files and generated output';body.append(heading);const list=document.createElement('ul');const items=Array.isArray(omissions)?omissions:typeof omissions==='object'?Object.entries(omissions as Record<string,unknown>).map(([key,value])=>`${key}: ${String(value)}`):[omissions];for(const item of items){const li=document.createElement('li');li.textContent=typeof item==='string'?item:typeof item==='object'&&item!==null&&'path' in item?`${String((item as any).path)} — ${String((item as any).reason??'Excluded')}`:String(item);list.append(li);}body.append(list);}
  if(run.state==='reviewFailed'||run.outputs?.some(o=>(o as any).reviewPassed===false)){const warning=document.createElement('p');warning.className='agents-review-warning';warning.textContent='The reviewer reported issues. Read the findings and changes before deciding whether to revise or apply.';body.append(warning);}
  for(const text of [...(run.warnings??[]),...(run.recoveryConflicts??[]).map(path=>'Recovery conflict: '+path)]){const warning=document.createElement('p');warning.className='agents-review-warning';warning.textContent=text;body.append(warning);}
  if(run.state==='awaitingApproval'){try{for(const text of await invoke<string[]>('agent_run_check',{id:run.id})){const warning=document.createElement('p');warning.className='agents-review-warning';warning.textContent=text;body.append(warning);}}catch(error){const warning=document.createElement('p');warning.className='agents-review-warning';warning.textContent='Apply check: '+String(error);body.append(warning);}if(destroyed||request!==reviewRequest)return;}
  const changes=run.changes??[];const count=document.createElement('p');count.className='agents-change-count';count.textContent=`${changes.length} changed files. Select a file for a read-only comparison. Left: original. Right: proposed.`;body.append(count);
  const files=document.createElement('div');files.className='agents-change-files';files.setAttribute('role','group');files.setAttribute('aria-label','Changed files');body.append(files);
  const caption=document.createElement('p');caption.className='agents-diff-caption';caption.setAttribute('role','status');caption.textContent='Choose a changed file.';body.append(caption);
  const compareHost=document.createElement('div');compareHost.className='agents-change-content';compareHost.style.height='min(50vh,420px)';compareHost.style.overflow='hidden';body.append(compareHost);
  let comparison:{destroy():void}|undefined,selection=0,closed=false;const dispose=()=>{closed=true;selection++;comparison?.destroy();comparison=undefined;compareHost.replaceChildren();reviewCleanups.delete(dispose);};reviewCleanups.add(dispose);
  const bytes=(text:string)=>new TextEncoder().encode(text).length;
  const unsupported=changes.some(change=>change.binary||bytes(change.before??'')>2*1024*1024||bytes(change.after??'')>2*1024*1024);
  if(unsupported){const warning=document.createElement('p');warning.className='agents-truncation';warning.textContent='Some changed files are binary or exceed the 2 MiB text limit. They cannot be fully reviewed here, so applying this run is disabled.';body.append(warning);}
  for(const change of changes){const choose=button(files,`${change.kind} · ${change.path}${change.binary?' (binary)':''}`,async()=>{
   const own=++selection;comparison?.destroy();comparison=undefined;compareHost.replaceChildren();for(const other of files.querySelectorAll('button'))other.setAttribute('aria-pressed',String(other===choose));
   caption.textContent=change.path+' · Original → Proposed';if(change.before_mode!==change.after_mode){const mode=(value:number|undefined)=>value==null?'none':(value&0o777).toString(8);caption.textContent+=` · Permissions ${mode(change.before_mode)} → ${mode(change.after_mode)}`;}
   if(change.binary){caption.textContent+=' · Binary preview unavailable.';return;}
   if(bytes(change.before??'')>2*1024*1024||bytes(change.after??'')>2*1024*1024){caption.textContent+=' · File exceeds 2 MiB; no truncated comparison is shown.';return;}
   const {renderCompare}=await import('./compare');if(closed||destroyed||own!==selection||!compareHost.isConnected)return;
   comparison=renderCompare(compareHost,change.before??'',change.after??'');
  });choose.setAttribute('aria-pressed','false');}
  files.onkeydown=e=>{if(!['ArrowDown','ArrowUp','Home','End'].includes(e.key))return;const all=[...files.querySelectorAll('button')];const index=all.indexOf(document.activeElement as HTMLButtonElement);e.preventDefault();const next=e.key==='Home'?0:e.key==='End'?all.length-1:Math.max(0,Math.min(all.length-1,index+(e.key==='ArrowDown'?1:-1)));all[next]?.focus();};
  const events=document.createElement('details');const eventTitle=document.createElement('summary');eventTitle.textContent='Run events';events.append(eventTitle);for(const event of (run.events??[]).slice(-100)){const p=document.createElement('p');p.textContent=`${event.kind}: ${event.message}`;events.append(p);}body.append(events);
  const actions:any[]=[{id:'agents-run-close',label:'Close',cancel:true}];
  if(run.state==='accountRequired'&&run.accountProgress){
   const progress=run.accountProgress;
   const step=run.workflow.steps[run.currentStep];
   const info=document.createElement('p');
   info.textContent=step.name+' · '+(progress.pendingReason??'Choose an account to continue.')+' The isolated files may contain partial work.';
   body.prepend(info);
   const ids=[step.accountId,...(step.fallbackAccountIds??[])];
   const panel=document.createElement('section');
   info.after(panel);
   const choice=select(panel,'Continue with',ids,progress.pendingAccountId??progress.selectedAccountId);
   for(const o of choice.options)o.textContent=describe(o.value)+(progress.exhaustedAccountIds.includes(o.value)?' · retry after reset':'');
   const consent=document.createElement('label');
   const paid=document.createElement('input');paid.type='checkbox';
   consent.append(paid,' Allow paid or unverified billing for this attempt');
   panel.append(consent);
   choice.onchange=()=>{paid.checked=false;};
   actions.push({id:'agents-use-fallback',label:'Continue role',run:()=>control(run,'useFallback',{accountId:choice.value,allowPaid:paid.checked})});
  }
  if(run.state==='reviewFailed'){if((run.reviewRound??0)<2&&(!run.workflow?.steps||run.workflow.steps.slice(0,run.currentStep).some(s=>s.write)))actions.push({id:'agents-run-revise',label:'Send findings back',run:()=>control(run,'revise')});const final=!run.workflow?.steps||run.currentStep>=run.workflow.steps.length-1;actions.push({id:'agents-run-review-anyway',label:final?'Review changes anyway':'Continue past these findings',run:()=>control(run,final?'reviewAnyway':'continueFindings')});}if(run.state==='awaitingApproval'&&run.reviewHash){actions.push({id:'agents-run-review-again',label:'Run review again',run:()=>control(run,'reviewAgain')});actions.push({id:'agents-run-reject',label:'Reject changes',run:()=>control(run,'reject')});if(!unsupported)actions.push({id:'agents-run-approve',label:'Apply reviewed changes',variant:'primary',run:()=>control(run,'approve')});}
  const dialog=createDialog({title:'Run review',body,actions,onClose:()=>{dispose();dialog.destroy();dialogs.delete(dialog);}});dialogs.add(dialog);dialog.open();
 }

 function deleteRun(run:Run){const body=document.createElement('p');body.textContent='Delete this run, its isolated files, baseline copies and saved results? This does not undo changes already applied to your project.';const dialog=createDialog({title:'Delete run?',body,actions:[{id:'agents-delete-run-cancel',label:'Cancel',cancel:true},{id:'agents-delete-run-confirm',label:'Delete run',variant:'danger',run:()=>control(run,'delete')}],onClose:()=>{dialog.destroy();dialogs.delete(dialog);}});dialogs.add(dialog);dialog.open();}
 function render(){const signature=JSON.stringify([accounts,runs,hooks.workspace(),hooks.ready(),busy]);if(signature===lastRender)return;lastRender=signature;const focused=document.activeElement as HTMLElement|null;const focusKey=focused?.closest<HTMLElement>('[data-agent-row]')?.dataset.agentRow;const focusLabel=focused?.textContent;location.textContent=hooks.workspace()||'Open a workspace to begin.';start.disabled=busy||!hooks.ready();accountList.replaceChildren();for(const a of accounts){const row=document.createElement('div');row.className='agents-account';row.dataset.agentRow='account:'+a.id;const label=document.createElement('span');label.textContent=`${a.name} · ${a.provider} · ${a.runtime}${a.hasSecret?' · key saved':''}`;row.append(label);button(row,'Edit',()=>accountForm(a));if(['codex','claude'].includes(a.provider)){button(row,'Sign in',()=>hooks.openTerminal(a.id,true));button(row,'Chat with fallback',()=>{if(chat.configure(a,accounts,revision)){root.hidden=true;resumeChat.hidden=false;host.scrollTop=0;}});
 button(row,'Open terminal',()=>hooks.openTerminal(a.id,false));}button(row,'Delete',()=>{const body=document.createElement('p');body.textContent=`Delete account ${a.name}? Its stored key will be removed. Existing provider logins are not deleted.`;const expected=revision;const dialog=createDialog({title:'Delete account?',body,actions:[{id:'agents-delete-cancel',label:'Cancel',cancel:true},{id:'agents-delete-confirm',label:'Delete account',variant:'danger',run:async()=>{await invoke('agent_accounts_delete',{id:a.id,revision:expected});await refresh();}}],onClose:()=>{dialog.destroy();dialogs.delete(dialog);}});dialogs.add(dialog);dialog.open();});accountList.append(row);}history.replaceChildren();for(const run of runs.slice(0,50)){const row=document.createElement('div');row.className='agents-run';row.dataset.agentRow='run:'+run.id;const text=document.createElement('span');text.textContent=`${run.task} · ${stateLabels[run.state]??run.state}`;row.append(text);button(row,'Details / review',()=>showRun(run));if(run.state==='recoveryRequired')button(row,'Recover interrupted apply',()=>control(run,'recover'));if(run.state==='running')button(row,'Pause after role',()=>control(run,'pause'));if(['paused','interrupted','failed','cancelled'].includes(run.state))button(row,'Resume',()=>control(run,'resume'));if(active(run)||run.state==='paused')button(row,'Cancel',()=>control(run,'cancel'));if(!active(run)&&run.state!=='recoveryRequired')button(row,'Delete run',()=>deleteRun(run));history.append(row);}if(focusKey&&focusLabel){const row=[...root.querySelectorAll<HTMLElement>('[data-agent-row]')].find(e=>e.dataset.agentRow===focusKey);[...row?.querySelectorAll('button')??[]].find(b=>b.textContent===focusLabel)?.focus();}}
 async function refresh(){if(destroyed||polling)return;polling=true;try{const [a,r]=await Promise.all([invoke<{revision:number;accounts:Account[]}>('agent_accounts_list'),invoke<Run[]>('agent_runs_list')]);if(destroyed)return;const changed=JSON.stringify(accounts)!==JSON.stringify(a.accounts);accounts=a.accounts;revision=a.revision;chat.sync(accounts,revision);runs=r;let assigned=false;if(defaultAccountsPending){defaultAccountsPending=false;const distro=/^wsl:\/\/([^/]+)/.exec(hooks.workspace())?.[1];const runtime=distro?'wsl:'+distro:'native';for(const step of workflow.steps)if(!step.accountId&&['implement','review'].includes(step.id)){step.accountId=accounts.find(a=>a.runtime===runtime&&a.provider===(step.id==='implement'?'codex':'claude'))?.id??'';assigned ||= !!step.accountId;}}render();if(changed||assigned||!steps.childElementCount)renderSteps();}catch(e){hooks.notice(e,true);}finally{polling=false;schedule();}}
 function schedule(){clearTimeout(timer);if(!destroyed&&(visible||runs.some(active)))timer=window.setTimeout(()=>void refresh(),2000);}
 renderSteps();return {workspaceChanged(){chat.clear();},open(){visible=true;root.hidden=false;chat.hide();void refresh();},close(){visible=false;root.hidden=true;chat.hide();schedule();},running:()=>busy||chat.running()||runs.some(active),refresh,destroy(){destroyed=true;reviewRequest++;for(const cleanup of [...reviewCleanups])cleanup();clearTimeout(timer);for(const dialog of dialogs)dialog.destroy();dialogs.clear();root.remove();}};
}
