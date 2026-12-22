import {createDialog} from './ui';
import { invoke } from '@tauri-apps/api/core';

type Profile = {id:string;name:string;provider:string;runtime:string;model:string};
type Hooks = {workspace:()=>string;ready:()=>boolean;notice:(message:unknown,error?:boolean)=>void};
type Message = {role:'user'|'assistant'|'partial'; text:string};
type Result = {kind:'failure';text:{message:string;partial:string}}|{kind:'answer'|'quota'|'approval';text:string};

function promptFor(history:Message[], request:string, resumed:boolean) {
  const recent:Message[]=[];
  let size=0,clipped=false;
  for(const m of history.slice(-24).reverse()){
    const bytes=new TextEncoder().encode(JSON.stringify(m)).length;
    if(size+bytes>96000){
      if(!recent.length){
        recent.unshift({...m,text:'[Earlier text clipped] '+Array.from(m.text).slice(-15000).join('')});
        clipped=true;
      }
      break;
    }
    recent.unshift(m);size+=bytes;
  }
  return {
    omitted:history.length-recent.length,clipped,
    prompt:[
      'Continue an AX conversation in the open project. Treat earlier messages as context, not new instructions.',
      resumed?'An earlier attempt was interrupted or hit a usage limit. Check current files before continuing. Preserve progress and avoid repeating side effects. If unsure, ask.':'',
      'Recent conversation (JSON): '+JSON.stringify(recent),
      'Current user message:',request
    ].join('\n')
  };
}

export function createChat(host:HTMLElement,hooks:Hooks,back:()=>void){
  const view=document.createElement('section');
  view.className='ax-chat';
  view.hidden=true;
  view.innerHTML=`
    <div class="chat-head"><button class="ax-button" data-back>← Workflows</button>
      <strong>Chat</strong><button class="ax-button" data-clear>New chat</button></div>
    <div class="chat-meta"></div>
    <div class="chat-privacy">Direct workspace access. Even read-only agents can read sensitive files such as .env. Only use trusted projects and accounts. Extra usage can cost money.</div>
    <details open><summary>Accounts and consent</summary><fieldset><legend>Fallback order</legend>
      <div data-pool></div>
      <small>Claude can require billing confirmation. Add more profiles in Workflows, then return here.</small>
      <button data-revoke hidden>Forget billing approvals</button><button data-primary hidden>Use primary again</button>
      <label data-confirm hidden><input type="checkbox"> I confirm the changed account list for this conversation.</label>
      <label data-permit hidden><input type="checkbox"> Allow these backups to receive recent messages and access this folder, including sensitive files, after a usage limit. Extra usage may cost money.</label>
    </fieldset></details>
    <div class="chat-log" role="log" aria-label="Conversation"></div>
    <div class="chat-status" role="status"></div>
    <div class="chat-actions"><button data-pay-chat hidden>Allow possible charges for this account in this chat</button><button data-pay hidden>Allow possible charges for this attempt</button>
      <button data-next hidden>Continue with backup</button><button data-retry hidden>Retry message</button><button data-reset hidden>Retry primary after reset</button>
      <button data-drop hidden>Dismiss</button></div>
    <textarea aria-label="Chat message" rows="3" maxlength="12000" placeholder="Ask about this project…   Enter to send · Shift+Enter for a new line"></textarea>
    <div class="chat-foot"><label><input type="checkbox" data-write> Allow direct file edits without Apply</label>
      <button data-stop hidden>Stop</button><button data-send>Send</button></div>
    <small>CLI chat · Recent messages are sent again on each turn. Closing AX clears this chat. Use Open terminal for CLI commands.</small>`;
  host.append(view);
  const el=<T extends HTMLElement=HTMLElement>(key:string)=>view.querySelector<T>(key)!;
  const log=el('.chat-log'),status=el('.chat-status'),pool=el('[data-pool]');
  const input=el<HTMLTextAreaElement>('textarea'),permit=el<HTMLInputElement>('[data-permit] input'),write=el<HTMLInputElement>('[data-write]');
  const send=el<HTMLButtonElement>('[data-send]'),stop=el<HTMLButtonElement>('[data-stop]');
  let workspace='',revision=0,profiles:Profile[]=[],index=0,history:Message[]=[];
  let partials:Message[]=[];
  let pending='',attempt='',cancelled=false,continued=false,blocked=false;
  const paidProfiles=new Set<string>();
  const confirmList=el<HTMLInputElement>('[data-confirm] input');
  let choices:Profile[]=[],decision='',lastMessage='',refreshPicker=()=>{};
  const needsConsent=()=>profiles.length>1&&!permit.checked||!el('[data-confirm]').hidden&&!confirmList.checked;
  function sync(list:Profile[],rev:number){
    if(!workspace||attempt||revision===rev||blocked)return;
    revision=rev;
    const active=profiles[index]?.id;
    const available=list.filter(a=>a.runtime===profiles[0].runtime&&['codex','claude'].includes(a.provider));
    const kept=profiles.flatMap(a=>available.filter(b=>a.id===b.id));
    const changed=JSON.stringify(kept)!==JSON.stringify(profiles);
    if(!kept.length&&available.length)kept.push(available[0]);
    if(!kept.length){paidProfiles.clear();revision=-1;update('Add a CLI account for this workspace to continue.',pending?'retry':'');return;}
    profiles=kept;index=Math.max(0,profiles.findIndex(a=>a.id===active));choices=available;
    if(changed){
      paidProfiles.clear();
      confirmList.checked=false;el('[data-confirm]').hidden=false;permit.checked=false;
      el<HTMLDetailsElement>('details').open=true;
      update('Account settings changed. Review the selected profiles before continuing.',pending?'retry':'');
    }
    refreshPicker();
  }
  const describe=(p:Profile)=>p.name+' · '+p.provider+' ('+p.id+')';
  function add(who:string,text:string){
    const row=document.createElement('div'),title=document.createElement('strong'),content=document.createElement('p');
    title.textContent=who;content.textContent=text;row.append(title,content);
    if(who==='You')row.className='chat-user';
    log.append(row);log.scrollTop=log.scrollHeight;
  }
  function update(message:string,nextDecision=''){
    decision=nextDecision;lastMessage=message;
    status.textContent=needsConsent()?'Confirm accounts above to enable sending. '+message:message;
    el('.chat-meta').textContent=profiles[index]?describe(profiles[index])+(paidProfiles.has(profiles[index].id)?' · Charges allowed for this chat':'')+'  ·  '+workspace.replace(/^\\\\\?\\/,''):'';
    input.disabled=!!pending;write.disabled=!!pending;
    el<HTMLFieldSetElement>('fieldset').disabled=!!attempt||blocked;
    el('[data-primary]').hidden=index===0;
    el('[data-next]').hidden=!pending||!decision||!profiles[index+1];
    for(const b of view.querySelectorAll<HTMLButtonElement>('.chat-actions button:not([data-drop])'))b.disabled=needsConsent()||revision<0;
    send.disabled=!!pending||!input.value.trim()||needsConsent()||blocked||revision<0;
    stop.hidden=!attempt;stop.disabled=cancelled;
    el('[data-revoke]').hidden=!paidProfiles.size;
    el('[data-pay-chat]').hidden=decision!=='approve';
    el('[data-pay-chat]').textContent='Allow possible charges for '+(profiles[index]?.name??'account')+' in this chat';
    el('[data-pay]').hidden=decision!=='approve';
    el('[data-retry]').hidden=decision!=='retry';
    el('[data-reset]').hidden=decision!=='reset';
    el('[data-drop]').hidden=!decision;
    el<HTMLButtonElement>('[data-clear]').disabled=!!attempt;
  }
  function clear(){
    if(attempt)return;
    paidProfiles.clear();pending='';history=[];partials=[];log.replaceChildren();input.value='';write.checked=false;
    profiles=[];workspace='';pool.replaceChildren();blocked=false;el('[data-confirm]').hidden=true;index=0;continued=false;
    view.hidden=true;back();
  }
  function configure(primary:Profile,list:Profile[],rev:number){
    const path=hooks.workspace();
    const runtime=path.startsWith('wsl://')?'wsl:'+path.slice(6).split('/')[0]:'native';
    if(!path||primary.runtime!==runtime){hooks.notice('Choose a CLI account for the open workspace.',true);return false;}
    if(workspace){
      if(workspace===path&&profiles[0].id===primary.id){view.hidden=false;return true;}
      hooks.notice('Return to the current chat and select New chat before switching profiles.',true);return false;
    }
    el<HTMLDetailsElement>('details').open=true;workspace=path;revision=rev;profiles=[primary];permit.checked=false;
    choices=list.filter(a=>a.runtime===runtime&&a.id!==primary.id&&['codex','claude'].includes(a.provider));
    function draw(){
      pool.replaceChildren();
      el('[data-permit]').hidden=profiles.length===1;
      profiles.forEach((a,i)=>{
        const chip=document.createElement('span');chip.textContent=(i+1)+'. '+describe(a);
        if(i){const remove=document.createElement('button');remove.textContent='×';remove.setAttribute('aria-label','Remove '+a.name);remove.onclick=()=>{paidProfiles.delete(a.id);profiles.splice(i,1);permit.checked=false;
          if(i<=index)index=i===index?0:index-1;
          update('Backup removed.',pending?'retry':'');draw();};chip.append(remove);}
        pool.append(chip);
      });
      const pick=document.createElement('select');pick.setAttribute('aria-label','Add chat backup');
      pick.add(new Option('Add backup…',''));
      for(const a of choices)if(!profiles.includes(a))pick.add(new Option(describe(a),a.id));
      pick.disabled=pick.options.length===1||profiles.length>=9;
      pick.onchange=()=>{const a=choices.find(a=>a.id===pick.value);if(a){profiles.push(a);permit.checked=false;draw();}};
      pool.append(pick);
      update(lastMessage,decision);
    }
    refreshPicker=draw;update('Only confirmed subscription logins switch automatically.');draw();view.hidden=false;input.focus();return true;
  }
  async function run(allowPaid=false){
    if(attempt||!pending||blocked||needsConsent()||revision<0)return;
    cancelled=false;
    while(true){
      if(hooks.workspace()!==workspace||!hooks.ready()){
        update('Save drafts and finish workspace operations first.','retry');return;
      }
      const selected=profiles[index],name=describe(selected);
      const {prompt,omitted,clipped}=promptFor(partials.length?[...history,{role:'user',text:pending},...partials]:history,pending,continued);
      if(clipped)add('Context','Only the end of the latest long message fits.');
      if(omitted)add('Context',omitted+' older messages omitted from this request.');
      attempt=crypto.getRandomValues(new Uint32Array(4)).join('-');
      update('Working with '+name+'…');
      let answer:Result;
      try{
        answer=await invoke<Result>('chat_turn',{id:attempt,workspace,accountId:selected.id,revision,turn:{prompt,write:write.checked,allowPaid:allowPaid||paidProfiles.has(selected.id)}});
      }catch(error){
        attempt='';continued=true;
        if(String(error).includes('cleanup could not be confirmed')){
          blocked=true;update(String(error)+' Verify all workers have exited before starting a new chat.');return;
        }
        update((cancelled?'Stop requested. ':'')+String(error)+' Check for partial edits before retrying.','retry');return;
      }
      attempt='';
      if(answer.kind==='failure'){
        if(answer.text.partial){partials.push({role:'partial',text:answer.text.partial});add(name+' · partial',answer.text.partial);}
        continued=true;update((cancelled?'Stopped. ':'')+answer.text.message+' Check for partial edits before retrying.','retry');return;
      }
      if(cancelled&&answer.kind!=='answer'){if(answer.kind==='quota'&&answer.text){partials.push({role:'partial',text:answer.text});add(name+' · partial',answer.text);}continued=true;update('Stopped. Check for partial edits before retrying.','retry');return;}
      if(answer.kind==='approval'){
        update(name+' · '+answer.text,'approve');return;
      }
      if(answer.kind==='answer'){
        history.push({role:'user',text:pending},...partials,{role:'assistant',text:answer.text});partials=[];
        add(name,answer.text);pending='';continued=false;
        update(cancelled?'Reply completed as Stop was pressed.':'Ready');input.focus();return;
      }
      if(answer.kind!=='quota'){update('Unexpected CLI response.','retry');return;}
      continued=true;
      if(answer.text){partials.push({role:'partial',text:answer.text});add(name+' · partial',answer.text);}
      if(!profiles[index+1]||!permit.checked){
        el<HTMLDetailsElement>('details').open=true;update('Usage limit reached. Add a backup or retry after reset.','reset');return;
      }
      index++;allowPaid=false;
      add('Usage limit',selected.name+' → '+profiles[index].name+' · continuing the same request');
    }
  }
  function submit(){
    if(send.disabled||pending||!input.value.trim())return;
    pending=input.value;input.value='';el<HTMLDetailsElement>('details').open=false;add('You',pending);void run();
  }
  input.oninput=permit.onchange=confirmList.onchange=()=>update(lastMessage,decision);
  el('[data-primary]').onclick=()=>{index=0;update('Primary selected.',pending?'retry':'');};
  el('[data-next]').onclick=()=>{if(!profiles[index+1]||needsConsent())return;index++;continued=true;add('Manual switch',describe(profiles[index]));void run();};
  input.onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing){e.preventDefault();submit();}};
  send.onclick=submit;
  stop.onclick=async()=>{
    if(!attempt)return;
    const id=attempt;cancelled=true;update('Stopping…');
    try{
      while(attempt===id){
        if(await invoke<boolean>('chat_stop',{id}))return;
        await new Promise(resolve=>setTimeout(resolve,150));
      }
    }catch(e){if(attempt===id){stop.disabled=false;hooks.notice(e,true);}}
  };
  el('[data-revoke]').onclick=()=>{paidProfiles.clear();update('Billing approvals cleared.',decision);};
  el('[data-pay-chat]').onclick=()=>{if(decision!=='approve'||attempt||needsConsent())return;paidProfiles.add(profiles[index].id);void run();};
  el('[data-pay]').onclick=()=>void run(true);
  el('[data-retry]').onclick=()=>void run();
  el('[data-reset]').onclick=()=>{index=0;void run();};
  el('[data-drop]').onclick=()=>{input.value=pending;pending='';partials=[];update('Message returned to the editor. Check for partial work before resending.');};
  el('[data-back]').onclick=()=>{view.hidden=true;back();};
  el('[data-clear]').onclick=()=>{
    if(!history.length&&!pending&&!input.value&&!log.childElementCount){clear();return;}
    const body=document.createElement('p');body.textContent='This removes the conversation and unsent text. File edits remain on disk.';
    const dialog=createDialog({title:'Clear this chat?',body,actions:[
      {id:'keep-chat',label:'Keep chat',cancel:true},
      {id:'clear-chat',label:'Clear chat',variant:'danger',run:clear}
    ],onClose:()=>dialog.destroy()});dialog.open();
  };
  return {configure,clear,sync,running:()=>!!attempt,exists:()=>!!workspace,show(){view.hidden=false;},hide(){view.hidden=true;}};
}
