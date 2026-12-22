import {test,expect,type Page} from '@playwright/test';
async function boot(page:Page, recovery='', failOpen=false){
 await page.addInitScript(({recovery,failOpen})=>{
 const w=window as any;w.isTauri=true;w.calls=[];w.recovery=recovery;w.failOpen=failOpen;w.disk={'a.ts':'const a=1;','b.ts':'const b=2;'};
 w.settings=JSON.stringify({version:1,terminal:{scrollback:3000,maxSessions:8,profiles:[{id:'cmd',label:'Command Prompt',command:'cmd',args:[]}]},language:{enabled:false,command:'tsc',args:['--lsp','--stdio']}});
 w.__TAURI_INTERNALS__={metadata:{currentWindow:{label:'main'}},callbacks:new Map(),next:0,transformCallback(fn:any){let id=++this.next;this.callbacks.set(id,fn);return id;},unregisterCallback(){},async invoke(c:string,a:any){w.calls.push({c,a});switch(c){
 case 'plugin:event|listen':if(a.event==='tauri://close-requested')w.close=this.callbacks.get(a.handler);return 1;
 case 'plugin:window|destroy':w.destroyed=true;return;
 case 'read_settings':return {path:'settings.json',text:w.settings};
 case 'write_settings':if(w.settings!==a.expected)throw Error('Settings changed on disk');w.settings=a.text;return {path:'settings.json',text:a.text};
 case 'read_recovery':return {text:w.recovery};case 'write_recovery':w.recovery=a.text;return;
 case 'archive_user_file':if(w.failArchive)throw Error('Archive denied');w.backup=w.recovery;w.recovery='';return 'recovery.json.bak';
 case 'plugin:dialog|open':return 'C:\\fixture';case 'open_workspace':if(w.failOpen)throw Error('Folder missing');return 'C:\\fixture';
 case 'watch_workspace':return;case 'git_changes':return [];case 'list_directory':return {entries:Object.keys(w.disk).map(path=>({name:path,path,directory:false})),truncated:false};
 case 'read_document':return {path:a.path,text:w.disk[a.path]};case 'read_file':return w.disk[a.path];
 case 'save_file':if(w.disk[a.path]!==a.expected)throw Error('Conflict');w.disk[a.path]=a.text;return null;
 case 'rename_entry':case 'trash_entry':if(w.delayOperation)await new Promise(resolve=>w.releaseOperation=resolve);if(c==='rename_entry'){w.disk[a.to]=w.disk[a.from];delete w.disk[a.from];}else delete w.disk[a.path];return '.lean-ide-trash/receipt';
 default:throw Error('Unexpected '+c);
 }}};
 },{recovery,failOpen});await page.goto('/');
}
async function open(page:Page,path='a.ts'){await page.locator(`#file-list button[title="${path}"]`).click();await expect(page.locator('#source-title')).toHaveText(path);}
async function workspace(page:Page){await boot(page);await page.locator('#welcome-open').click();}
test('corrupt recovery remains intact through failed archive and Escape',async({page})=>{
 await boot(page,'{broken');await expect(page.locator('#restore-dialog')).toBeVisible();await page.keyboard.press('Escape');await expect(page.locator('#restore-dialog')).toBeVisible();
 await page.evaluate(()=>{(window as any).failArchive=true;});await page.locator('#restore-no').click();await expect(page.locator('#restore-error')).toContainText('Archive denied');expect(await page.evaluate(()=>(window as any).recovery)).toBe('{broken');expect(await page.evaluate(()=>(window as any).calls.some((x:any)=>x.c==='write_recovery'))).toBe(false);
 await page.evaluate(()=>{(window as any).failArchive=false;});await page.locator('#restore-no').click();await expect(page.locator('#restore-dialog')).not.toBeVisible();expect(await page.evaluate(()=>(window as any).backup)).toBe('{broken');
});
test('missing workspace keeps drafts and exposes restore error',async({page})=>{
 const saved=JSON.stringify({version:1,root:'C:\\gone',active:'file:a.ts',tabs:[{path:'a.ts',baseline:'old',text:'draft',dirty:true}]});await boot(page,saved,true);await page.locator('#restore-yes').click();await expect(page.locator('#restore-error')).toContainText('Folder missing');await page.keyboard.press('Escape');await expect(page.locator('#restore-dialog')).toBeVisible();expect(await page.evaluate(()=>(window as any).recovery)).toBe(saved);
});
test('clean native close flushes saved buffer before destroying',async({page})=>{
 await workspace(page);await open(page);await page.locator('.cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.insertText('// draft');await expect.poll(()=>page.evaluate(()=>(window as any).recovery)).toContain('// draft');await page.keyboard.press('Control+s');await expect(page.locator('#save-file')).toBeDisabled();await page.evaluate(()=>{const w=window as any;w.close({event:'tauri://close-requested',id:1,payload:null});});await expect.poll(()=>page.evaluate(()=>(window as any).destroyed)).toBe(true);const saved=await page.evaluate(()=>JSON.parse((window as any).recovery));expect(saved.tabs[0].dirty).toBe(false);expect(saved.tabs[0].text).toBe('');
});
test('settings compare the exact loaded text and reject external edits',async({page})=>{
 await workspace(page);await page.locator('#settings-open').click();const expected=await page.evaluate(()=>(window as any).settings);await page.evaluate(()=>{(window as any).settings+=' ';});await page.locator('#settings-save').click();await expect(page.locator('#settings-error')).toContainText('changed on disk');expect(await page.evaluate(()=>(window as any).calls.find((x:any)=>x.c==='write_settings').a.expected)).toBe(expected);expect(await page.evaluate(()=>(window as any).settings)).toBe(expected+' ');
});
for(const kind of ['rename','trash'])test(`delayed ${kind} locks editing and retains unrelated tabs`,async({page})=>{
 await workspace(page);await open(page,'a.ts');await open(page,'b.ts');await page.evaluate(()=>{(window as any).delayOperation=true;});await page.locator('#file-list button[title="a.ts"]').click({button:'right'});await page.locator(kind==='rename'?'#file-rename':'#file-trash').click();if(kind==='rename'){await page.locator('#file-path-input').fill('renamed.ts');await page.locator('#file-dialog-submit').click();}else await page.locator('#discard-yes').click();await expect.poll(()=>page.evaluate(()=>!!(window as any).releaseOperation)).toBe(true);await expect(page.locator('#source')).toHaveAttribute('inert','');await page.keyboard.press('Escape');if(kind==='rename')await expect(page.locator('#file-dialog')).toBeVisible();await page.evaluate(()=>(window as any).releaseOperation());await expect(page.locator('#source')).not.toHaveAttribute('inert','');await expect(page.locator('#source-title')).toHaveText('b.ts');await expect(page.locator('#source .cm-content')).toContainText('const b=2');
});
