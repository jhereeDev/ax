/** Native modal foundations. Content is supplied as DOM nodes, never interpreted HTML. */
let serial = 0;
type Action = {id: string; label: string; variant?: 'primary'|'secondary'|'danger'; cancel?: boolean; run?: ()=>void|false|Promise<void|false>};
export type DialogOptions = {id?:string;title:string;description?:string;body:Node;actions:Action[];dismissible?:boolean;onClose?:(value:string)=>void};
const focusable = (root:HTMLElement) => [...root.querySelectorAll<HTMLElement>('button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),a[href],[tabindex]:not([tabindex="-1"])')].filter(e=>!e.hidden&&e.getClientRects().length>0&&!e.closest('[inert]'));
export function createDialog(options:DialogOptions){
 const element=document.createElement('dialog');element.id=options.id??`ax-dialog-${++serial}`;element.className='ax-dialog';element.tabIndex=-1;
 const title=document.createElement('h2');title.id=element.id+'-title';title.textContent=options.title;element.setAttribute('aria-labelledby',title.id);element.append(title);
 if(options.description){const desc=document.createElement('p');desc.id=element.id+'-description';desc.className='ax-dialog-description';desc.textContent=options.description;element.setAttribute('aria-describedby',desc.id);element.append(desc);}
 const body=document.createElement('div');body.className='ax-dialog-body';body.append(options.body);element.append(body);
 const error=document.createElement('p');error.className='ax-dialog-error';error.setAttribute('role','alert');error.hidden=true;element.append(error);
 const footer=document.createElement('div');footer.className='ax-dialog-actions';element.append(footer);document.body.append(element);
 let pending=false,destroyed=false,previous:HTMLElement|null=null,backdropDown=false;const disabled=new Map<HTMLButtonElement|HTMLInputElement|HTMLSelectElement|HTMLTextAreaElement,boolean>();
 const setError=(message:unknown)=>{error.textContent=String(message??'');error.hidden=!error.textContent;};
 const setPending=(value:boolean)=>{if(pending===value)return;pending=value;element.setAttribute('aria-busy',String(value));if(value){for(const control of element.querySelectorAll<HTMLButtonElement|HTMLInputElement|HTMLSelectElement|HTMLTextAreaElement>('button,input,select,textarea')){disabled.set(control,control.disabled);control.disabled=true;}}else{for(const [control,was] of disabled)control.disabled=was;disabled.clear();}};
 const close=(value='cancel')=>{if(!pending&&element.open)element.close(value);};
 for(const action of options.actions){const button=document.createElement('button');button.type='button';button.id=action.id;button.textContent=action.label;button.className=`ax-button ax-button-${action.variant??'secondary'}`;button.addEventListener('click',async()=>{if(pending||destroyed)return;if(action.cancel){close(action.id);return;}setError('');setPending(true);try{const result=await action.run?.();if(!destroyed){setPending(false);if(result!==false)close(action.id);}}catch(e){if(!destroyed){setPending(false);setError(e instanceof Error?e.message:e);button.focus();}}});footer.append(button);}
 element.addEventListener('cancel',e=>{if(pending||options.dismissible===false)e.preventDefault();});
 element.addEventListener('close',()=>{if(destroyed)return;const target=previous;previous=null;if(target?.isConnected&&!target.closest('[inert]'))target.focus();options.onClose?.(element.returnValue);});
 const outside=(e:PointerEvent)=>{const r=element.getBoundingClientRect();return e.target===element&&(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom);};
 element.addEventListener('pointerdown',e=>{backdropDown=outside(e);});element.addEventListener('pointerup',e=>{if(backdropDown&&outside(e)&&options.dismissible!==false)close();backdropDown=false;});
 element.addEventListener('keydown',e=>{if(e.key!=='Tab')return;const items=focusable(element);const first=items[0],last=items.at(-1);if(!first){e.preventDefault();element.focus();}else if(e.shiftKey&&(document.activeElement===first||document.activeElement===element)){e.preventDefault();last?.focus();}else if(!e.shiftKey&&document.activeElement===last){e.preventDefault();first.focus();}});
 return {element,body,open(initialFocus?:HTMLElement){if(destroyed||element.open)return;previous=document.activeElement instanceof HTMLElement?document.activeElement:null;element.returnValue='cancel';setError('');element.showModal();(initialFocus&&element.contains(initialFocus)?initialFocus:focusable(element)[0]??element).focus();},close,setPending,setError,destroy(){if(destroyed)return;setPending(false);close();destroyed=true;element.remove();if(previous?.isConnected)previous.focus();previous=null;}};
}
/** Suggestions stay in memory. Callers must pass non-secret names/paths/models only. */
export function attachSuggestions(input:HTMLInputElement,values:readonly string[]){
 if(input.type==='password')throw Error('Suggestions are not permitted for secret inputs.');
 const previous=input.getAttribute('list');const list=document.createElement('datalist');list.id=`ax-suggestions-${++serial}`;input.setAttribute('list',list.id);document.body.append(list);
 const update=(items:readonly string[])=>{list.replaceChildren();for(const value of [...new Set(items)].filter(v=>v.length>0&&v.length<=1024&&!/[\x00-\x1f]/.test(v)).slice(0,100)){const option=document.createElement('option');option.value=value;list.append(option);}};update(values);
 return {update,destroy(){if(input.getAttribute('list')===list.id){if(previous===null)input.removeAttribute('list');else input.setAttribute('list',previous);}list.remove();}};
}
export function labelledInput(label:string,options:{id?:string;value?:string;placeholder?:string;type?:'text'|'password';suggestions?:readonly string[]}={}){
 const field=document.createElement('label');field.className='ax-field';const text=document.createElement('span');text.textContent=label;const input=document.createElement('input');input.id=options.id??`ax-input-${++serial}`;input.type=options.type??'text';input.value=options.value??'';input.placeholder=options.placeholder??'';field.htmlFor=input.id;field.append(text,input);const suggestions=options.suggestions?attachSuggestions(input,options.suggestions):undefined;return {field,input,destroy:()=>{suggestions?.destroy();field.remove();}};
}
export function createMenu(trigger:HTMLButtonElement,items:{label:string;disabled?:boolean;run:()=>void}[]){
 const menu=document.createElement('div');menu.id=`ax-menu-${++serial}`;menu.className='ax-menu';menu.setAttribute('role','menu');menu.hidden=true;document.body.append(menu);trigger.setAttribute('aria-haspopup','menu');trigger.setAttribute('aria-controls',menu.id);trigger.setAttribute('aria-expanded','false');
 const close=(restore=false)=>{menu.hidden=true;trigger.setAttribute('aria-expanded','false');if(restore&&trigger.isConnected)trigger.focus();};
 for(const item of items){const b=document.createElement('button');b.type='button';b.textContent=item.label;b.disabled=!!item.disabled;b.setAttribute('role','menuitem');b.tabIndex=-1;b.onclick=()=>{close(true);item.run();};menu.append(b);}
 const open=(last=false)=>{const r=trigger.getBoundingClientRect();menu.hidden=false;menu.style.position='fixed';menu.style.left=Math.max(4,Math.min(r.left,innerWidth-menu.offsetWidth-4))+'px';menu.style.top=Math.max(4,Math.min(r.bottom+4,innerHeight-menu.offsetHeight-4))+'px';trigger.setAttribute('aria-expanded','true');const enabled=focusable(menu);(last?enabled.at(-1):enabled[0])?.focus();};
 const click=()=>menu.hidden?open():close(true);const triggerKey=(e:KeyboardEvent)=>{if(e.key==='ArrowDown'||e.key==='ArrowUp'){e.preventDefault();open(e.key==='ArrowUp');}};
 trigger.addEventListener('click',click);trigger.addEventListener('keydown',triggerKey);
 menu.addEventListener('keydown',e=>{if(e.key==='Escape'){e.preventDefault();close(true);}else if(e.key==='Tab')close(true);else if(['ArrowDown','ArrowUp','Home','End'].includes(e.key)){e.preventDefault();const options=focusable(menu);const i=options.indexOf(document.activeElement as HTMLElement);const next=e.key==='Home'?0:e.key==='End'?options.length-1:e.key==='ArrowDown'?(i+1)%options.length:(i-1+options.length)%options.length;options[next]?.focus();}});
 const outside=(e:PointerEvent)=>{if(!menu.contains(e.target as Node)&&!trigger.contains(e.target as Node))close();};document.addEventListener('pointerdown',outside);
 return {element:menu,open,close,destroy(){close();trigger.removeEventListener('click',click);trigger.removeEventListener('keydown',triggerKey);document.removeEventListener('pointerdown',outside);trigger.removeAttribute('aria-controls');trigger.removeAttribute('aria-haspopup');trigger.removeAttribute('aria-expanded');menu.remove();}};
}
