import {expect,type Page} from '@playwright/test';
type Options={startup?:string|null;recovery?:string;accounts?:number;recent?:string[];abandoned?:number};
export async function boot(page:Page,options:Options={}){
 await page.addInitScript((o:Options)=>{const w=window as any;if(w.top!==w)return;w.isTauri=true;w.calls=[];w.terms={};
  if(!localStorage.getItem('ax.projects.v1'))localStorage.setItem('ax.projects.v1',JSON.stringify((o.recent??['wsl://archlinux/home/me/shop']).map((path,i)=>({path,opened:i+1}))));
  w.disk={'a.ts':'const a = 1;\nconst b = 2;\n','b.ts':'let x = 1;\n'};w.head={'a.ts':'const a = 0;\n','b.ts':'let x = 0;\n'};w.staged=new Set();w.recovery=o.recovery??'';
  const accounts=[['c1','Claude One','claude'],['c2','Claude Two','claude'],['x1','Codex One','codex'],['x2','Codex Two','codex']].slice(0,o.accounts??4).map(([id,name,provider])=>({id,name,provider,runtime:'native',model:'',authMode:'cli-isolated'}));
  const changes=()=>Object.keys(w.disk).filter(p=>w.disk[p]!==w.head[p]).map(path=>({path,status:w.staged.has(path)?'M ':' M'}));
  w.__TAURI_INTERNALS__={metadata:{currentWindow:{label:'main'}},callbacks:new Map(),next:0,transformCallback(fn:any){const id=++this.next;this.callbacks.set(id,fn);return id;},unregisterCallback(){},async invoke(c:string,a:any){w.calls.push({c,a});
   switch(c){case'read_settings':return{path:'s',text:w.settings??''};case'read_recovery':return{text:w.recovery};case'write_recovery':if(a.text&&w.slowRecovery)await new Promise(r=>setTimeout(r,500));w.recovery=a.text;return;case'save_file':w.disk[a.path]=a.text;return null;case'read_terminal_checkpoints':return{text:''};
   case'startup_folder':return o.startup??null;case'plugin:dialog|open':return w.pick??'C:\\fixture';case'open_workspace':if(w.slowOpen)await new Promise(r=>setTimeout(r,700));if(w.failOpen)throw Error('Folder no longer exists');return a.path;case'abandoned_drafts':return o.abandoned??0;case'git_branch':return'main';
   case'agent_accounts_list':return{revision:1,accounts};case'agent_runs_list':return[];case'list_directory':return{truncated:false,entries:Object.keys(w.disk).map(path=>({name:path,path,directory:false}))};
   case'git_changes':if(w.slowChanges)await new Promise(r=>setTimeout(r,700));return changes();case'git_compare':return{original:w.head[a.path]??'',current:w.disk[a.path]??'',status:' M',review:'seen:'+w.disk[a.path]};case'read_document':return{path:a.path,text:w.disk[a.path]};case'read_file':return w.disk[a.path];
   case'git_stage':if(a.staged&&a.reviewed&&a.reviewed!=='seen:'+w.disk[a.path])throw Error('The file changed after you opened this review.');a.staged?w.staged.add(a.path):w.staged.delete(a.path);return;case'git_revert':if(a.expected!=='seen:'+w.disk[a.path])throw Error('The file changed after you opened this review.');w.disk[a.path]=w.head[a.path];return'.lean-ide-trash/1/'+a.path;
   case'windows_build_number':return 22631;case'close_workspace':if(w.slowClose)await new Promise(r=>setTimeout(r,500));return;case'start_terminal':if(w.slowStart)await new Promise(r=>setTimeout(r,500));w.terms[a.id]=a;a.output.onmessage(new TextEncoder().encode('\x1b[?2004hready\r\n❯ ').buffer);return null;
   case'stop_terminal':if(w.failStop)return{state:'stopped',warning:'still running',cleanupConfirmed:false};return{state:'stopped',warning:null,cleanupConfirmed:true};default:return null;}}};
 },options);
 await page.goto('/');
}
export const calls=(page:Page,name:string)=>page.evaluate(n=>(window as any).calls.filter((x:any)=>x.c===n).map((x:any)=>x.a),name);
export const say=(page:Page,index:number,text:string)=>page.evaluate(({index,text})=>{const w=window as any;(Object.values(w.terms)[index] as any).output.onmessage(new TextEncoder().encode(text).buffer);},{index,text});
export async function opened(page:Page,options:Options={}){await boot(page,options);await page.locator('#welcome-open').click();await expect(page.locator('#workspace-name')).toContainText('fixture');}

