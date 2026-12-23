import {uiIcon} from './ui-icons';
import {plainText} from './paste';
import {acceptsMessage,classify,statusLabel,type AgentStatus} from './agent-status';
import {invoke,Channel} from '@tauri-apps/api/core';
import type {Terminal} from '@xterm/xterm';import type {FitAddon} from '@xterm/addon-fit';import type {Profile,Settings} from './settings';
/**
 * launching: start_terminal was called and has not answered, so the backend may or may not know this id.
 * launched: it answered with success. closing: remove the tab once nothing is left running.
 */
export type Item={id:number;profile:Profile;host:HTMLElement;term?:Terminal;fit?:FitAddon;starting:boolean;running:boolean;cancelled:boolean;launching?:boolean;launched?:boolean;closing?:boolean;removed?:boolean;workspace:string;stopWarning?:string;cleanupConfirmed?:boolean;cleanupIncomplete?:boolean;stopping?:Promise<boolean>;pending:number;input:Promise<void>;resize:Promise<void>;closed?:string;error?:boolean;status:AgentStatus;title:string;progress?:boolean};
type Hooks={workspace?:()=>string;checkpoint?:(item:Item,text:string)=>void;gridOpened?:()=>void;notice:(message:unknown,error?:boolean)=>void;changed:()=>void;activity:()=>void;confirm:(message:string)=>Promise<boolean>;openFile:(path:string,line?:number)=>void;status?:(item:Item,previous:AgentStatus)=>void};
const MAX_INPUT=256*1024;
/** Drop everything a terminal could act on; an embedded ESC [ 201 ~ would end the paste early. Tabs and line breaks stay. */
/** Why context cannot be inserted now, or undefined. Without bracketed paste a shell would run each line. */
function refusal(item?:Item){
 if(!item||item.removed||item.closing||item.cancelled||!item.running)return'Select a running terminal first.';
 if(item.starting||!item.term)return'Wait until the terminal has started.';
 if(!item.term.modes.bracketedPasteMode)return`${item.profile.label} does not accept safe multi-line paste. Start an agent in it first, or copy the text yourself.`;
}
export function createTerminals(host:HTMLElement,tabs:HTMLElement,hooks:Hooks,settings:()=>Settings){
 const items:Item[]=[];let active:number|undefined;let split:'none'|'columns'|'rows'|'grid'='none';let zoom=false;let build:Promise<number|null>|undefined;let serial=Date.now()*1000+Math.floor(Math.random()*1000);
 const current=()=>items.find(t=>t.id===active);const alive=()=>items.filter(t=>t.running||t.starting);
 const fitOne=(item:Item)=>{if(!item.term||!item.host.clientWidth||!item.host.clientHeight)return;item.fit?.fit();if(item.running&&!item.starting){const rows=item.term.rows,cols=item.term.cols;item.resize=item.resize.then(()=>item.running?invoke<void>('terminal_resize',{id:item.id,rows,cols}):undefined).catch(e=>hooks.notice(e,true));}};
 let frame=0;const fit=()=>{cancelAnimationFrame(frame);frame=requestAnimationFrame(()=>items.forEach(fitOne));};
 new ResizeObserver(fit).observe(host);
 const isAgent=(item:Item)=>['claude','codex'].includes(item.profile.command);
 function paintStatus(item:Item){
  item.host.dataset.status=item.status;
  const chip=item.host.querySelector<HTMLElement>('.pane-status');
  if(chip&&chip.dataset.status!==item.status){chip.dataset.status=item.status;chip.textContent=statusLabel[item.status];}
  const tab=tabs.querySelector<HTMLElement>(`[data-terminal="${item.id}"]`);if(tab)tab.dataset.status=item.status;
 }
 /** The last lines with text on the live screen; scrolled-back history may show old questions. */
 function bottomRows(item:Item){const lines:string[]=[],term=item.term;if(!term)return'';const buffer=term.buffer.active;
  for(let i=buffer.baseY+term.rows-1;i>=buffer.baseY&&lines.length<16;i--){const line=buffer.getLine(i)?.translateToString(true)??'';if(line.trim())lines.unshift(line);}
  return lines.join('\n');
 }
 function updateStatus(item:Item){
  if(item.removed)return;
  let next:AgentStatus=item.starting?'starting':!item.running?'exited':'ready';
  if(next==='ready'&&isAgent(item)&&item.term){
   const lines=bottomRows(item);
   next=classify({title:item.title,screen:lines,progress:item.progress});
  }
  if(next===item.status){paintStatus(item);return;}
  const previous=item.status;item.status=next;paintStatus(item);hooks.status?.(item,previous);
 }
 setInterval(()=>{for(const item of items)if(item.running||item.starting)updateStatus(item);},500);
 function render(){tabs.replaceChildren();host.querySelectorAll('.terminal-divider').forEach(e=>e.remove());const visible=zoom?'none':split;
 host.dataset.split=visible;
 host.style.setProperty('--grid-cols',String(items.length<=1?1:items.length<=4?2:3));
 host.style.setProperty('--grid-rows',String(Math.ceil(items.length/(items.length<=4?2:3))||1));
 for(const item of items){item.host.hidden=visible==='none'&&item.id!==active;item.host.classList.toggle('active',item.id===active);
 const focus=item.host.querySelector<HTMLButtonElement>('.pane-focus')!;
 focus.hidden=split==='none'||items.length<2;
 focus.textContent=zoom?'Restore':'Expand';
 focus.title=(zoom?'Restore layout':'Expand '+item.profile.label);
 const tab=document.createElement('button');tab.className='terminal-tab'+(item.id===active?' selected':'');tab.textContent=`${item.profile.label} ${item.starting?'◌':item.running?'●':'○'}`;tab.title=item.profile.command+' '+item.profile.args.join(' ');tab.dataset.terminal=String(item.id);tab.onclick=()=>{active=item.id;render();item.term?.focus();};const close=document.createElement('button');close.append(uiIcon('close'));close.setAttribute('aria-label',`Close terminal ${item.profile.label}`);close.onclick=()=>void remove(item);const wrapper=document.createElement('span');wrapper.append(tab,close);tabs.append(wrapper);}if(visible==='columns'||visible==='rows')for(let i=0;i<items.length-1;i++){
 const left=items[i].host,right=items[i+1].host,divider=document.createElement('div');divider.className='terminal-divider';divider.tabIndex=0;divider.setAttribute('role','separator');divider.setAttribute('aria-label','Resize terminal split');divider.setAttribute('aria-orientation',split==='columns'?'vertical':'horizontal');left.after(divider);
 const resize=(delta:number)=>{const horizontal=split==='columns',a=horizontal?left.clientWidth:left.clientHeight,b=horizontal?right.clientWidth:right.clientHeight,total=a+b,min=horizontal?140:80,next=Math.max(min,Math.min(total-min,a+delta));left.style.flex=`${next} 1 0px`;right.style.flex=`${total-next} 1 0px`;fit();};
 divider.onkeydown=e=>{if(['ArrowLeft','ArrowUp','ArrowRight','ArrowDown'].includes(e.key)){e.preventDefault();resize(['ArrowLeft','ArrowUp'].includes(e.key)?-16:16);}};
 divider.onpointerdown=e=>{e.preventDefault();divider.setPointerCapture(e.pointerId);let last=split==='columns'?e.clientX:e.clientY;divider.onpointermove=m=>{const next=split==='columns'?m.clientX:m.clientY;resize(next-last);last=next;};divider.onpointerup=()=>{divider.onpointermove=null;divider.releasePointerCapture(e.pointerId);};divider.onpointercancel=()=>{divider.onpointermove=null;};};
 }items.forEach(updateStatus);hooks.changed();fit();}
 /** Stop a session. While its start is unanswered the backend may not know it yet, so spawn stops it again afterwards. */
 function stopItem(item:Item,drain=false):Promise<boolean>{
  if(item.stopping)return item.stopping;
  const work=async()=>{
   if(!item.running&&!item.starting)return item.cleanupConfirmed!==false;
   item.cancelled=true;
   if(!item.launching&&!item.launched){item.running=false;item.starting=false;item.cleanupConfirmed=true;hooks.notice('Session stopped.');hooks.activity();render();return true;}
   try{
    const out=await invoke<{state:string;warning:string|null;cleanupConfirmed:boolean}>('stop_terminal',{id:item.id,drain});
    if(item.launching||out.state==='cancelling'){hooks.notice('Cancelling terminal startup…');return false;}
    item.running=false;item.starting=false;
    // A later empty stop reply must never erase an earlier cleanup failure.
    item.cleanupIncomplete ||= out.cleanupConfirmed!==true;
    item.cleanupConfirmed=!item.cleanupIncomplete;
    if(!item.cleanupConfirmed)item.stopWarning??=out.warning??'Process cleanup could not be confirmed.';
    if(out.warning)hooks.notice(out.warning,true);else hooks.notice(item.closed??'Session stopped.',item.error);
    hooks.checkpoint?.(item,snapshot(item));hooks.activity();return item.cleanupConfirmed;
   }catch(e){item.cleanupConfirmed=false;item.stopWarning??=String(e);hooks.checkpoint?.(item,snapshot(item));hooks.notice(e,true);return false;}finally{render();}
  };
  item.stopping=work().finally(()=>{item.stopping=undefined;});return item.stopping;
 }
 function discard(item:Item){
  if(item.removed)return;
  item.removed=true;item.term?.dispose();item.host.remove();
  const index=items.indexOf(item);if(index>=0)items.splice(index,1);
  if(active===item.id)active=items.at(-1)?.id;
  if(items.length<2)zoom=false;
  if(!items.length)split='none';
  render();
 }
 async function remove(item:Item){
  if((item.running||item.starting)&&!(await hooks.confirm(`Stop ${item.profile.label} and close this terminal?`)))return;
  item.closing=true;await stopItem(item);
  if(!item.running&&!item.starting)discard(item);
  else if(!item.launching)item.closing=false; // Stopping failed: keep the tab so it can be retried.
 }
 function input(item:Item,data:string){if(!item.running&&!item.starting)return;if(item.pending+data.length>MAX_INPUT){hooks.notice('Input queue full; paste a smaller block.',true);return;}item.pending+=data.length;item.input=item.input.then(async()=>{if(item.cancelled)return;for(const chunk of data.match(/.{1,4096}/gsu)??[]){if(item.cancelled)return;await invoke('terminal_write',{id:item.id,data:chunk});}}).catch(e=>hooks.notice(e,true)).finally(()=>{item.pending-=data.length;});}
 async function spawn(profile:Profile){if(items.length>=settings().terminal.maxSessions){hooks.notice('Close a terminal tab before adding another.',true);return;}
  const panel=document.createElement('section');panel.className='terminal-pane';const label=document.createElement('div');label.className='terminal-pane-title';const labelText=document.createElement('span');labelText.className='pane-label';labelText.textContent=profile.label;const chip=document.createElement('span');chip.className='pane-status';label.append(labelText,chip);const body=document.createElement('div');body.className='terminal-instance';panel.append(label,body);host.append(panel);
  const item:Item={status:'starting',title:'',id:++serial,profile:structuredClone(profile),host:panel,starting:true,running:true,cancelled:false,workspace:hooks.workspace?.()??'',pending:0,input:Promise.resolve(),resize:Promise.resolve()};const focus=document.createElement('button');focus.className='pane-focus';focus.type='button';
  const expand=()=>{if(items.length<2||split==='none')return;active=item.id;zoom=!zoom;render();item.term?.focus();};
  focus.onclick=expand;label.ondblclick=e=>{if(e.target!==focus)expand();};label.append(focus);
  items.push(item);active=item.id;zoom=false;
  if(items.length===4){split='grid';hooks.gridOpened?.();}
  panel.addEventListener('focusin',()=>{if(active!==item.id){active=item.id;render();}});render();
  let timeout:ReturnType<typeof setTimeout>|undefined;let toolsWarning:string|null=null;
  try{const {createTerminal}=await import('./terminal-view');build??=invoke<number|null>('windows_build_number').catch(e=>{build=undefined;throw e;});const number=await build;if(item.removed)return;const made=createTerminal(body,m=>hooks.notice(m,true),number,hooks.confirm,settings().terminal.scrollback);item.term=made.terminal;item.fit=made.fit;item.term.onData(data=>input(item,data));
   item.term.onTitleChange(title=>{item.title=title.slice(0,200);});
   item.term.parser.registerOscHandler(9,data=>{const m=/^4;(\d)/.exec(data);if(m)item.progress=m[1]!=='0';return true;});
   let captureTimer:ReturnType<typeof setTimeout>|undefined;
   item.term.onWriteParsed(()=>{if(!hooks.checkpoint||captureTimer||!['claude','codex'].includes(item.profile.command)||item.profile.login)return;
     captureTimer=setTimeout(()=>{captureTimer=undefined;if(!item.removed)hooks.checkpoint?.(item,snapshot(item));},10000);
   });
   item.term.registerLinkProvider({provideLinks:(line,callback)=>{const text=item.term!.buffer.active.getLine(line-1)?.translateToString(true)??'';const links=[];const re=/((?:[A-Za-z]:[\\/])?[\w./\\-]+\.[\w]+):(\d+)(?::(\d+))?/g;let m;while((m=re.exec(text))!==null){const path=m[1],ln=Number(m[2]);links.push({range:{start:{x:m.index+1,y:line},end:{x:m.index+m[0].length,y:line}},text:m[0],activate:()=>hooks.openFile(path,ln)});}callback(links);}});
   if(item.cancelled){item.running=false;item.starting=false;render();return;}item.fit.fit();
   // The backend pauses at 64 KiB unacknowledged. Report in groups so small redraws do not cost one call each.
   let parsed=0,ackTimer:ReturnType<typeof setTimeout>|undefined;
   const acknowledge=(length:number)=>{parsed+=length;const report=()=>{clearTimeout(ackTimer);ackTimer=undefined;const bytes=parsed;parsed=0;if(bytes&&item.running)void invoke('terminal_ack',{id:item.id,bytes}).catch(e=>hooks.notice(e,true));};if(parsed>=16384)report();else ackTimer??=setTimeout(report,12);};
   const output=new Channel<ArrayBuffer|number[]>();output.onmessage=bytes=>{
    if(item.removed||item.cancelled&&!item.running)return;
    // WebView IPC can deliver a byte array or an ArrayBuffer. Capture the count before xterm consumes it.
    const chunk=new Uint8Array(bytes),length=chunk.byteLength;
    if(!length)return;
    hooks.activity();item.term!.write(chunk,()=>acknowledge(length));};
   const lifecycle=new Channel<{kind:string;exit_code?:number;message?:string}>();lifecycle.onmessage=e=>{item.closed=e.kind==='closed'?`Session exited with code ${e.exit_code}.`:`Terminal error: ${e.message}`;item.error=e.kind!=='closed';if(!item.starting)void stopItem(item,e.kind==='closed');};
   timeout=setTimeout(()=>void stopItem(item),15000);
   item.launching=true;
   try{toolsWarning=await invoke<string|null>('start_terminal',{id:item.id,profile:profile.command,args:profile.args,accountId:profile.accountId,login:profile.login,rows:item.term.rows,cols:item.term.cols,output,lifecycle});item.launched=true;}finally{item.launching=false;}
   item.starting=false;item.running=true;
   if(item.cancelled){if(!(await stopItem(item))&&item.running&&!item.stopWarning)await stopItem(item);}else if(item.closed)await stopItem(item,!item.error);else{fitOne(item);item.term.focus();hooks.notice(toolsWarning??`Started ${profile.label}`,!!toolsWarning);}
  }catch(e){item.running=false;item.starting=false;if(item.cancelled){item.cleanupConfirmed=false;item.stopWarning=String(e);hooks.checkpoint?.(item,snapshot(item));}hooks.notice(e,true);}finally{clearTimeout(timeout);if(item.closing){if(item.running)item.closing=false;else discard(item);}render();}
  return item;
 }
 function snapshot(item:Item):string{
  const buffer=item.term?.buffer.active;if(!buffer)return '';
  const lines:string[]=[];let size=0;
  for(let i=buffer.length-1;i>=0&&size<24000;i--){const line=buffer.getLine(i)?.translateToString(true)??'';lines.unshift(line);size+=line.length+1;}
  return plainText(lines.join('\n')).slice(-24000).trim();
 }
 /** Insert text without submitting it. Callers show the user what is inserted. */
 async function insert(id:number,text:string){
  const item=items.find(t=>t.id===id);if(!item)throw Error('That terminal is closed.');
  const clean=plainText(text);if(!clean.trim())throw Error('There is no text to insert.');
  if(clean.length>MAX_INPUT-16)throw Error('The selection exceeds the 256 KiB input limit.');
  if(item.term)await new Promise<void>(done=>item.term!.write('',done));
  updateStatus(item);const reason=refusal(item);if(reason)throw Error(reason);
  if(item.status==='waiting')throw Error(`${item.profile.label} is asking you a question. Answer it first, then send again.`);
  if(!acceptsMessage(bottomRows(item)))throw Error(`AX cannot see the message box of ${item.profile.label}.`);
  active=item.id;render();item.term!.paste(clean);item.term!.focus();
 }
 function arrange(mode:'none'|'columns'|'rows'|'grid'){zoom=false;split=mode;if(mode==='grid')hooks.gridOpened?.();items.forEach(t=>t.host.style.flex='1 1 0px');render();}
 return {spawn,insert,arrange,
 focus:(id:number)=>{const item=items.find(t=>t.id===id);if(!item)return;active=id;render();item.term?.focus();},
 zoom:()=>{if(items.length<2)return false;if(split==='none'){arrange(items.length>2?'grid':'columns');current()?.term?.focus();return false;}zoom=!zoom;render();current()?.term?.focus();return zoom;},
 snapshot:(id:number)=>{const item=items.find(t=>t.id===id);return item?snapshot(item):'';},sessions:()=>[...items],
 stopForSwitch:async(id:number)=>{const item=items.find(t=>t.id===id);if(!item)throw Error('Source terminal is no longer available.');if(!(await stopItem(item)))throw Error('Source cleanup is not confirmed. No successor was started. '+(item.stopWarning??'Wait for startup cancellation.'));},
 replaceStopped:async(id:number,profile:Profile)=>{
  const item=items.find(t=>t.id===id);if(!item||item.running||item.starting||item.cleanupConfirmed===false)throw Error('Source must be confirmed stopped before switching.');
  const at=items.indexOf(item);items.splice(at,1);item.host.hidden=true;
  const next=await spawn(profile);
  if(!next||!next.running||next.cancelled){if(next&&!next.running&&!next.starting&&next.cleanupConfirmed!==false)discard(next);items.splice(at,0,item);active=next&&(next.running||next.starting||next.cleanupConfirmed===false)?next.id:item.id;render();throw Error('The next CLI did not start. The source pane and saved handoff were retained.');}
  item.removed=true;item.term?.dispose();item.host.remove();return next;
 },
 insertPrepared:async(id:number,text:string)=>{
  const item=items.find(t=>t.id===id);if(!item)throw Error('Target terminal closed.');
  const reason=refusal(item);if(reason)throw Error(reason);
  const before=snapshot(item);
  if(!(await hooks.confirm(`Is ${item.profile.label} at its normal message prompt, with no login, trust or permission question? Insert the reviewed handoff without submitting it?`)))return false;
  await new Promise<void>(done=>item.term!.write('',done));
  const problem=refusal(item);if(problem||snapshot(item)!==before)throw Error(problem??'The terminal changed while confirming. Check its prompt and try again.');
  const clean=new TextDecoder().decode(new TextEncoder().encode(plainText(text)));if(clean.length>64000)throw Error('Handoff exceeds 64,000 characters.');
  active=item.id;render();item.term!.paste(clean);item.term!.focus();return true;
 },stop:()=>current()?stopItem(current()!):Promise.resolve(),remove:()=>current()?remove(current()!):Promise.resolve(),fit,anyRunning:()=>alive().length>0,count:()=>items.length,active:()=>current(),toggleSplit:(axis:'columns'|'rows'|'grid')=>{zoom=false;split=split===axis?'none':axis;if(split==='grid')hooks.gridOpened?.();items.forEach(t=>t.host.style.flex='1 1 0px');render();},send:async(text:string)=>{
  const item=current(),clean=plainText(text);let reason=refusal(item);
  if(!reason&&!clean.trim())reason='There is no text to insert.';
  if(!reason&&clean.length>MAX_INPUT-16)reason='Context exceeds the 256 KiB input limit. Select a smaller part.';
  if(reason||!item){hooks.notice(reason,true);return;}
  const removed=clean.length<text.length?' Control characters were removed.':'';
  if(!(await hooks.confirm(`Insert context into ${item.profile.label}? It will not be submitted.${removed}`)))return;
  // Let output that already arrived take effect, then look again: the program may have changed or ended meanwhile.
  if(item.term&&!item.removed)await new Promise<void>(done=>item.term!.write('',done));
  reason=current()===item?refusal(item):'Another terminal was selected.';
  if(reason){hooks.notice(`Nothing was inserted. ${reason}`,true);return;}
  item.term!.paste(clean);item.term!.focus();
 },dispose:async()=>{const all=[...items];await Promise.all(all.map(item=>stopItem(item)));/* Keep whatever did not stop visible. One that is still launching closes itself when it answers. */all.forEach(item=>{if(item.launching)item.closing=true;});all.filter(item=>!item.running&&!item.starting&&item.cleanupConfirmed!==false).forEach(discard);}};
}
