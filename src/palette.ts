import {uiIcon} from './ui-icons';
export type Command={id:string;label:string;detail?:string;group:string;icon?:string;keys?:string;disabled?:string|false;run:()=>unknown};
/** Rank: whole phrase first, then word starts, then letters in order. Returns undefined when it does not match. */
export function score(query:string,text:string):number|undefined{
 const q=query.trim().toLowerCase(),t=text.toLowerCase();if(!q)return 0;
 const at=t.indexOf(q);if(at===0)return 1000;if(at>0)return /\W/.test(t[at-1])?800:600;
 let total=0,from=0;
 for(const c of q){if(c===' ')continue;const i=t.indexOf(c,from);if(i<0)return;total+=i===0||/\W/.test(t[i-1])?12:i===from?6:1;from=i+1;}
 return total;
}
export function createPalette(commands:()=>Command[],notice:(message:unknown,error?:boolean)=>void){
 const dialog=document.createElement('dialog');dialog.id='command-palette';dialog.setAttribute('aria-label','Command palette');
 const input=document.createElement('input');input.id='palette-input';input.placeholder='Type a command, project or AI…';input.autocomplete='off';input.spellcheck=false;
 input.setAttribute('role','combobox');input.setAttribute('aria-expanded','true');input.setAttribute('aria-controls','palette-list');input.setAttribute('aria-label','Search commands');
 const list=document.createElement('div');list.id='palette-list';list.setAttribute('role','listbox');list.setAttribute('aria-label','Commands');
 dialog.append(input,list);document.body.append(dialog);
 let shown:Command[]=[],index=0,previous:Element|null=null,only:string|undefined;
 function paint(){[...list.querySelectorAll<HTMLElement>('[role=option]')].forEach((row,i)=>{row.setAttribute('aria-selected',String(i===index));if(i===index){row.scrollIntoView({block:'nearest'});input.setAttribute('aria-activedescendant',row.id);}});}
 function render(){
  const query=input.value,all=commands().filter(c=>!only||c.group===only);
  shown=query.trim()?all.map(c=>({c,s:Math.max(score(query,c.label)??-1,(score(query,`${c.group} ${c.detail??''}`)??-1)*.5)})).filter(v=>v.s>=0).sort((a,b)=>b.s-a.s).map(v=>v.c).slice(0,50):all;
  index=0;list.replaceChildren();let group='';
  shown.forEach((command,i)=>{
   if(!query.trim()&&command.group!==group){group=command.group;const heading=document.createElement('div');heading.className='palette-group';heading.textContent=group;list.append(heading);}
   const row=document.createElement('div');row.id='palette-option-'+i;row.className='palette-row';row.setAttribute('role','option');row.setAttribute('aria-disabled',String(!!command.disabled));
   const text=document.createElement('span');text.className='palette-text';text.textContent=command.label;
   const detail=document.createElement('small');detail.textContent=command.disabled||command.detail||'';
   row.append(uiIcon(command.icon??'chevron'),text,detail);if(command.keys){const keys=document.createElement('kbd');keys.textContent=command.keys;row.append(keys);}
   row.onpointermove=()=>{if(index!==i){index=i;paint();}};row.onclick=()=>choose(i);list.append(row);
  });
  if(!shown.length){const empty=document.createElement('p');empty.textContent='Nothing matches.';list.append(empty);}
  paint();
 }
 function choose(i:number){
  const command=shown[i];if(!command)return;if(command.disabled){notice(command.disabled,true);return;}
  previous=null;dialog.close();void Promise.resolve().then(command.run).catch(e=>notice(e,true));
 }
 input.oninput=render;
 input.onkeydown=e=>{
  if(e.key==='ArrowDown'||e.key==='ArrowUp'){e.preventDefault();if(shown.length){index=(index+(e.key==='ArrowDown'?1:-1)+shown.length)%shown.length;paint();}}
  else if(e.key==='Enter'&&!e.isComposing){e.preventDefault();choose(index);}
 };
 dialog.addEventListener('pointerdown',e=>{if(e.target===dialog){const r=dialog.getBoundingClientRect();if(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom)dialog.close();}});
 dialog.addEventListener('close',()=>{const target=previous;previous=null;if(target instanceof HTMLElement&&target.isConnected)target.focus();});
 return {open(group?:string){if(document.querySelector('dialog[open]'))return;only=group;previous=document.activeElement;input.value='';input.placeholder=group?`Search ${group.toLowerCase()}…`:'Type a command, project or AI…';render();dialog.showModal();input.focus();}};
}
