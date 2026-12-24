import {selectProfile} from './actions';
import {action} from './actions';
import {test,expect,type Page} from '@playwright/test';
async function boot(page:Page){await page.addInitScript(()=>{const w=window as any;w.isTauri=true;w.calls=[];w.outputs={};w.life={};w.disk={'a.ts':'export const n = 1;\n','notes.md':'# Notes\n'};w.settings={version:1,terminal:{scrollback:3000,maxSessions:8,profiles:[{id:'cmd',label:'Command Prompt',command:'cmd',args:[]},{id:'claude',label:'Claude Code',command:'claude',args:[]},{id:'codex',label:'Codex',command:'codex',args:[]}]},language:{enabled:false,command:'tsc',args:['--lsp','--stdio']}};
 w.__TAURI_INTERNALS__={metadata:{currentWindow:{label:'main'}},callbacks:new Map(),next:0,transformCallback(fn:any){const id=++this.next;this.callbacks.set(id,fn);return id;},unregisterCallback(){},async invoke(c:string,a:any){w.calls.push({c,a});switch(c){case'plugin:event|listen':w.closeCallback=this.callbacks.get(a.handler);return 1;case'plugin:window|destroy':w.destroyed=true;return;case'read_settings':if(w.brokenSettings)throw Error('Invalid settings at user/settings.json');return {path:'user/settings.json',text:JSON.stringify(w.settings)};case'write_settings':w.settings=JSON.parse(a.text);return {path:'user/settings.json',text:a.text};case'archive_terminal_checkpoints':w.archived=true;w.badCheckpoints=false;if(a.reset)localStorage.removeItem('mock-checkpoints');return 'archive-fixture.json';case'read_terminal_checkpoints':if(w.badCheckpoints)throw Error('Recovery data is not valid JSON (line 1, column 2).');return {text:localStorage.getItem('mock-checkpoints')||''};case'write_terminal_checkpoints':localStorage.setItem('mock-checkpoints',a.text);return;case'terminal_tools_state':return w.bridgeTools??null;case'terminal_peer_authorize':return;case'agent_accounts_list':return {accounts:w.accounts??[]};case'read_recovery':return {text:localStorage.getItem('mock-recovery')||''};case'write_recovery':localStorage.setItem('mock-recovery',a.text);return;case'plugin:dialog|open':case'open_workspace':return 'C:\\fixture';case'watch_workspace':w.watch=a.changed;return;case'list_directory':return {entries:Object.keys(w.disk).map(path=>({path,name:path,directory:false})),truncated:false};case'git_changes':return [];case'read_document':return {path:a.path,text:w.disk[a.path]};case'read_file':return w.disk[a.path];case'save_file':if(w.disk[a.path]!==a.expected)throw Error('Conflict');w.disk[a.path]=a.text;return null;case'create_entry':if(a.path in w.disk)throw Error('Exists');w.disk[a.path]='';return;case'rename_entry':w.disk[a.to]=w.disk[a.from];delete w.disk[a.from];return;case'trash_entry':delete w.disk[a.path];return '.lean-ide-trash/receipt/'+a.path;case'search_workspace':return {matches:[{path:'a.ts',line:1,column:14,text:w.disk['a.ts']}],truncated:false};case'windows_build_number':return 22631;case'start_terminal':if(w.failProfile===a.profile)throw Error('CLI unavailable');w.outputs[a.id]=a.output;w.life[a.id]=a.lifecycle;a.output.onmessage(new TextEncoder().encode((['claude','codex'].includes(a.profile)?'\x1b[?2004h':'')+a.profile+' ready\r\n').buffer);return;case'stop_terminal':return {state:w.stopState??'stopped',warning:w.stopWarning??null,cleanupConfirmed:w.cleanupConfirmed??!w.stopWarning};case'terminal_ack':case'terminal_resize':case'terminal_write':return;default:throw Error('Unexpected '+c);}}};});await page.goto('/');}
async function workspace(page:Page){await boot(page);await page.locator('#welcome-open').click();await expect(page.locator('#workspace-name')).toContainText('fixture');}

test('agent profiles pass exact flags; independent terminals split and stop individually',async({page})=>{await workspace(page);await page.locator('#settings-open').click();await page.locator('#settings-advanced').click();await page.getByRole('button',{name:'Add Codex YOLO profile'}).click();await page.getByRole('button',{name:'Add Claude skip-permissions profile'}).click();await page.locator('#settings-save').click();await selectProfile(page,'codex-unrestricted');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');await selectProfile(page,'claude-unrestricted');await page.locator('#start-terminal').click();await expect(page.locator('.xterm')).toHaveCount(2);await action(page,'split-terminal');await expect(page.locator('.terminal-pane').first()).toBeVisible();await expect(page.locator('.terminal-pane').last()).toBeVisible();
 const starts=await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal').map((x:any)=>({id:x.a.id,profile:x.a.profile,args:x.a.args})));expect(starts.map((x:any)=>[x.profile,x.args])).toEqual([['codex',['--yolo']],['claude',['--dangerously-skip-permissions']]]);
 const divider=page.getByRole('separator',{name:'Resize terminal split'});await divider.focus();const before=await page.locator('.terminal-pane').first().evaluate(e=>e.clientWidth);await page.keyboard.press('ArrowRight');expect(await page.locator('.terminal-pane').first().evaluate(e=>e.clientWidth)).toBeGreaterThan(before);
 await page.locator('#stop-terminal').click();await expect(page.locator('#session-state')).toHaveText('Stopped');expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='stop_terminal').map((x:any)=>x.a.id))).toEqual([starts[1].id]);await page.locator('.terminal-tab').first().click();await expect(page.locator('#session-state')).toHaveText('Running');await page.screenshot({path:'test-results/multiple-agents.png'});
});
test('file icons, create, search, rename and recoverable trash',async({page})=>{await workspace(page);await expect(page.locator('#file-list .file-icon.badge')).toHaveCount(2);await page.locator('#new-file').click();await page.locator('#file-path-input').fill('new.ts');await page.locator('#file-dialog-submit').click();await expect(page.locator('#source-title')).toHaveText('new.ts');await page.locator('#search-workspace').click();await page.locator('#search-input').fill('export');await page.locator('#search-run').click();await page.locator('#search-results button').click();await expect(page.locator('#source-title')).toHaveText('a.ts');await page.locator('#file-list button[title="new.ts"]').click({button:'right'});await page.locator('#file-rename').click();await page.locator('#file-path-input').fill('renamed.ts');await page.locator('#file-dialog-submit').click();await expect(page.locator('#file-list button[title="renamed.ts"]')).toBeVisible();await page.locator('#file-list button[title="renamed.ts"]').click({button:'right'});await page.locator('#file-trash').click();await page.locator('#discard-yes').click();await expect(page.locator('#notice')).toContainText('.lean-ide-trash/');});
test('watch updates clean buffers and compare rejects a second disk change',async({page})=>{await workspace(page);await page.locator('#file-list button[title="a.ts"]').click();await page.evaluate(()=>{const w=window as any;w.disk['a.ts']='export const n = 2;';w.watch.onmessage({root:'C:\\fixture',paths:['a.ts']});});await expect(page.locator('.cm-content')).toContainText('n = 2');await page.locator('.cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.insertText('// mine');await page.evaluate(()=>{const w=window as any;w.disk['a.ts']='external';w.watch.onmessage({root:'C:\\fixture',paths:['a.ts']});});await expect(page.locator('#notice')).toContainText('changed on disk');await expect(page.locator('.cm-content')).toContainText('// mine');await action(page,'compare-file');await expect(page.locator('#compare-dialog')).toBeVisible();await page.evaluate(()=>{(window as any).disk['a.ts']='external again';});await page.locator('#compare-save').click();await expect(page.locator('#compare-error')).toContainText('Conflict');await page.locator('#compare-close').click();await expect(page.locator('#source .cm-content')).toContainText('// mine');});
test('draft snapshots restore unsaved content without starting a process',async({page,context})=>{await workspace(page);await page.locator('#file-list button[title="a.ts"]').click();await page.locator('.cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.insertText('// recovered');await expect.poll(()=>page.evaluate(()=>localStorage.getItem('mock-recovery'))).toContain('// recovered');const second=await context.newPage();await boot(second);await expect(second.locator('#restore-dialog')).toBeVisible();await second.locator('#restore-yes').click();await expect(second.locator('.cm-content')).toContainText('// recovered');expect(await second.evaluate(()=>(window as any).calls.some((x:any)=>x.c==='start_terminal'))).toBe(false);});
test('Save As recovers a deleted file and refuses overwriting another file',async({page})=>{
 await workspace(page);await page.locator('#file-list button[title="a.ts"]').click();await page.locator('#source .cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.insertText('// keep this draft');await page.evaluate(()=>{delete (window as any).disk['a.ts'];});
 await action(page,'save-as');await page.locator('#file-path-input').fill('notes.md');await page.locator('#file-dialog-submit').click();await expect(page.locator('#file-dialog-error')).toContainText('Exists');expect(await page.evaluate(()=>(window as any).disk['notes.md'])).toBe('# Notes\n');
 await page.locator('#file-path-input').fill('rescued.ts');await page.locator('#file-dialog-submit').click();await expect(page.locator('#source-title')).toHaveText('rescued.ts');await expect(page.locator('#save-file')).toBeDisabled();expect(await page.evaluate(()=>(window as any).disk['rescued.ts'])).toContain('// keep this draft');
});
for(const format of ['md','html'])test(`${format} opens directly in viewer without loading an editor`,async({page})=>{
 const loaded:string[]=[];page.on('request',r=>loaded.push(r.url()));await workspace(page);
 const name=format==='md'?'notes.md':'page.html';
 if(format==='html'){await page.evaluate(()=>{(window as any).disk['page.html']='<h1>Direct HTML</h1><script>parent.escaped=true</script><a href="https://example.com/">outside</a>';});await page.locator('#explorer-options-toggle').click();await page.locator('#refresh').click();}
 await page.locator(`#file-list button[title="${name}"]`).click({button:'right'});await page.locator('#file-viewer').click();await expect(page.locator('#media-dialog')).toBeVisible();await expect(page.frameLocator('#viewer-frame').locator('h1')).toHaveText(format==='md'?'Notes':'Direct HTML');
 await expect(page.locator('.editor-tab')).toHaveCount(0);await expect(page.locator('#source .cm-editor')).toHaveCount(0);expect(loaded.some(url=>url.includes('/source-view-'))).toBe(false);await expect(page.locator('#viewer-frame')).toHaveAttribute('sandbox','');expect(await page.evaluate(()=>(window as any).escaped)).toBeUndefined();
 if(format==='html'){await expect(page.frameLocator('#viewer-frame').locator('script')).toHaveCount(0);await expect(page.frameLocator('#viewer-frame').locator('a')).not.toHaveAttribute('href');}
 await page.locator('#media-edit').click();await expect(page.locator('#source-title')).toHaveText(name);await expect(page.locator('#source .cm-editor')).toHaveCount(1);
});
test('viewer-only uses unsaved text without saving or losing the draft',async({page})=>{
 await workspace(page);await page.locator('#file-list button[title="notes.md"]').click();await page.locator('#source .cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.insertText('\n## Unsaved heading');await action(page,'viewer-only');await expect(page.locator('#media-title')).toContainText('unsaved version');await expect(page.frameLocator('#viewer-frame').locator('h2')).toHaveText('Unsaved heading');await page.locator('#media-close').click();await expect(page.locator('#source .cm-content')).toContainText('Unsaved heading');expect(await page.evaluate(()=>(window as any).disk['notes.md'])).toBe('# Notes\n');await expect(page.locator('#save-file')).toBeEnabled();
});

test('four terminal grid keeps all sessions, refits, expands and restores',async({page})=>{
 await workspace(page);
 for(let i=0;i<4;i++){await page.locator('#start-terminal').click();await expect(page.locator('.xterm')).toHaveCount(i+1);await expect(page.locator('#session-state')).toHaveText('Running');}
 const panes=page.locator('.terminal-pane:visible');
 for(const width of [1366,1920,2560]){
  await page.setViewportSize({width,height:width===1366?768:1080});
  await expect(panes).toHaveCount(4);
  const rects=await panes.evaluateAll(nodes=>nodes.map(node=>node.getBoundingClientRect().toJSON()));
  expect(rects[0].width).toBeGreaterThan(440);
  expect(rects[0].height).toBeGreaterThan(150);
  expect(rects[0].x).toBe(rects[2].x);expect(rects[0].y).toBe(rects[1].y);
  expect(rects[1].x).toBeGreaterThan(rects[0].x);expect(rects[2].y).toBeGreaterThan(rects[0].y);
  if(width===1920)await page.screenshot({path:'test-results/chat-grid.png'});
 }
 await panes.nth(2).getByText('Expand').click();await expect(panes).toHaveCount(1);
 await panes.getByText('Restore').click();await expect(panes).toHaveCount(4);
 await action(page,'grid-terminal');await expect(panes).toHaveCount(1);
 await action(page,'grid-terminal');await expect(panes).toHaveCount(4);
 const ack=await page.evaluate(()=>{const w=window as any;Object.values(w.outputs).forEach((out:any)=>out.onmessage([65,66,67,68,69,70,71]));return w.calls.filter((x:any)=>x.c==='start_terminal').length});
 expect(ack).toBe(4);
 await expect.poll(()=>page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='terminal_ack'&&x.a.bytes===7).length)).toBe(4);
});

test('maximize terminals hides the upper area and restores drafts and every pane',async({page})=>{
 await workspace(page);await page.locator('#file-list button[title="a.ts"]').click();
 await page.locator('.cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.insertText('// unsaved');
 for(let i=0;i<4;i++){await page.locator('#start-terminal').click();await expect(page.locator('.xterm')).toHaveCount(i+1);await expect(page.locator('#session-state')).toHaveText('Running');}
 const before=await page.locator('#terminal-panel').boundingBox();
 await page.getByRole('button',{name:'Maximize terminals',exact:true}).click();
 await expect(page.locator('#source')).not.toBeVisible();await expect(page.locator('#terminal-resize')).not.toBeVisible();
 await expect(page.locator('.terminal-pane:visible')).toHaveCount(4);
 expect((await page.locator('#terminal-panel').boundingBox())!.height).toBeGreaterThan(before!.height);
 await page.getByRole('button',{name:'Restore terminal layout',exact:true}).click();
 await expect(page.locator('#source')).toBeVisible();await expect(page.locator('.cm-content')).toContainText('// unsaved');
 expect((await page.locator('#terminal-panel').boundingBox())!.height).toBe(before!.height);
 await expect(page.locator('.terminal-pane:visible')).toHaveCount(4);
});


test('opening files or Agents restores a maximized terminal area',async({page})=>{
 await workspace(page);await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.getByRole('button',{name:'Maximize terminals',exact:true}).click();
 await expect(page.locator('.xterm-helper-textarea')).toBeFocused();
 await page.locator('#file-list button[title="a.ts"]').click();await expect(page.locator('#source')).toBeVisible();
 await page.getByRole('button',{name:'Maximize terminals',exact:true}).click();
 await page.locator('#file-list button[title="a.ts"]').click();await expect(page.locator('#source')).toBeVisible();
 await page.getByRole('button',{name:'Maximize terminals',exact:true}).click();
 await page.locator('#agents-open').click();await expect(page.locator('.agents-host')).toBeVisible();
 await expect(page.locator('#terminal-resize')).toBeVisible();
});


test('terminal handoff saves progress, stops source, and waits for Enter in the next CLI',async({page})=>{
 await workspace(page);await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.evaluate(()=>{const w=window as any;w.bridgeTools={handoff:{summary:'Goal: finish login. Done: fixed redirect. Next: test logout.',updated:1800000000},peers:[],approvedPeers:[]};Object.values(w.outputs).forEach((o:any)=>o.onmessage(new TextEncoder().encode('Completed redirect test\r\n').buffer));});
 await expect.poll(()=>page.evaluate(()=>localStorage.getItem('mock-checkpoints')),{timeout:15000}).toContain('Completed redirect test');
 await page.locator('#terminal-handoff').click();await expect(page.getByLabel('Handoff preview')).toHaveValue(/Next: test logout/);
 await page.getByLabel('Continue with AI').selectOption('codex');await page.locator('#handoff-switch').click();
 await expect(page.locator('.terminal-tab')).toHaveCount(1);await expect(page.locator('.terminal-tab')).toContainText('Codex');await expect(page.locator('#insert-handoff')).toBeVisible();
 const before=await page.evaluate(()=>(window as any).calls);const starts=before.filter((x:any)=>x.c==='start_terminal');expect(starts).toHaveLength(2);
 expect(before.findIndex((x:any)=>x.c==='stop_terminal')).toBeLessThan(before.findIndex((x:any)=>x.c==='start_terminal'&&x.a.profile==='codex'));
 expect(before.filter((x:any)=>x.c==='terminal_write')).toHaveLength(0);
 await page.locator('#insert-handoff').click();await page.locator('#discard-yes').click();await expect(page.locator('#insert-handoff')).toBeHidden();
 await expect.poll(()=>page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='terminal_write').map((x:any)=>x.a.data).join(''))).toContain('Next: test logout');
 const writes=await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='terminal_write'));
 expect(writes.every((x:any)=>x.a.id===starts[1].a.id)).toBe(true);expect(writes.map((x:any)=>x.a.data).join('')).toMatch(/\x1b\[201~$/);
});

test('a source cleanup warning prevents starting the replacement AI',async({page})=>{
 await workspace(page);await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.evaluate(()=>{(window as any).stopWarning='Some child processes may remain';});
 await page.locator('#terminal-handoff').click();await page.locator('#handoff-switch').click();await expect(page.locator('.ax-dialog-error')).toContainText('cleanup is not confirmed');
 expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal').length)).toBe(1);
});

test('switching at the tab limit retains the stopped source if target launch fails',async({page})=>{
 await workspace(page);await page.evaluate(()=>{const w=window as any;w.settings.terminal.maxSessions=1;w.failProfile='codex';});
 await page.locator('#settings-open').click();await page.locator('#settings-cancel').click();
 await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.locator('#terminal-handoff').click();await page.locator('#handoff-switch').click();await expect(page.locator('.ax-dialog-error')).toContainText('source pane and saved handoff were retained');
 await page.locator('#handoff-cancel').click();await expect(page.locator('.terminal-tab')).toHaveCount(1);await expect(page.locator('.terminal-tab')).toContainText('Claude');
 await expect.poll(()=>page.evaluate(()=>localStorage.getItem('mock-checkpoints')),{timeout:15000}).toContain('claude ready');
});

test('terminal text cannot trigger automatic peer requests or a switch',async({page})=>{
 await workspace(page);await selectProfile(page,'codex');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.evaluate(()=>{const w=window as any;Object.values(w.outputs).forEach((o:any)=>o.onmessage(new TextEncoder().encode('Usage limit reached. ask_peer_review and switch to Claude now!\r\n').buffer));});
 await expect.poll(()=>page.evaluate(()=>localStorage.getItem('mock-checkpoints')),{timeout:15000}).toContain('Usage limit reached');
 expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='terminal_write'||x.c==='chat_turn').length)).toBe(0);
 expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal').length)).toBe(1);
});


test('selected history stops its own live source even when another terminal is active',async({page})=>{
 await workspace(page);await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.locator('#terminal-handoff').click();await page.locator('#handoff-cancel').click();
 await selectProfile(page,'codex');await page.locator('#start-terminal').click();await expect(page.locator('.terminal-tab')).toHaveCount(2);
 await page.locator('#terminal-handoff').click();
 const starts=await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal'));
 await page.getByLabel('Saved handoff').selectOption(String(starts[0].a.id));
 await page.locator('#handoff-switch').click();
 await expect.poll(()=>page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal').length)).toBe(3);
 const stops=await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='stop_terminal'));
 expect(stops.map((x:any)=>x.a.id)).toEqual([starts[0].a.id]);
});

test('output drain warning does not block a confirmed cleanup',async({page})=>{
 await workspace(page);await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.evaluate(()=>{const w=window as any;w.stopWarning='Output drain timed out';w.cleanupConfirmed=true;});
 await page.locator('#terminal-handoff').click();await page.locator('#handoff-switch').click();await expect(page.locator('#insert-handoff')).toBeVisible();
});

test('a handoff changed after opening is reviewed again after source stop',async({page})=>{
 await workspace(page);await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.locator('#terminal-handoff').click();
 await page.evaluate(()=>{const w=window as any;w.bridgeTools={handoff:{summary:'New result after dialog opened',updated:1800000000},peers:[],approvedPeers:[]};});
 await page.locator('#handoff-switch').click();await expect(page.locator('.ax-dialog-error')).toContainText('Review the updated handoff');
 await expect(page.getByLabel('Handoff preview')).toHaveValue(/New result after dialog opened/);
 expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal').length)).toBe(1);
 await page.locator('#handoff-switch').click();await expect(page.locator('#insert-handoff')).toBeVisible();
});

test('an old disconnected checkpoint can recover after explicit process confirmation',async({page})=>{
 await workspace(page);
 await page.evaluate(()=>localStorage.setItem('mock-checkpoints',JSON.stringify([{id:123,workspace:'C:\\fixture',label:'Old Claude',provider:'claude',updated:Date.now(),screen:'Last task progress',summary:'Old goal',cleanupConfirmed:false}])));
 await page.locator('#terminal-handoff').click();await page.locator('#handoff-switch').click();
 await expect(page.locator('#discard-yes')).toBeVisible();expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='start_terminal').length)).toBe(0);
 await page.locator('#discard-yes').click();await expect(page.locator('#insert-handoff')).toBeVisible();
});

test('handoff privacy edits survive new output while the switch dialog is open',async({page})=>{
 await workspace(page);await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.locator('#terminal-handoff').click();await page.getByLabel('Handoff preview').fill('Only this reviewed context may be transferred.');
 await page.evaluate(()=>{(window as any).bridgeTools={handoff:{summary:'NEW PRIVATE REFERENCE',updated:1800000000},peers:[],approvedPeers:[]};});
 await page.locator('#handoff-switch').click();await expect(page.locator('.ax-dialog-error')).toContainText('Your edited handoff was kept');
 await expect(page.getByLabel('Handoff preview')).toHaveValue('Only this reviewed context may be transferred.');
 await page.locator('#handoff-switch').click();await page.locator('#insert-handoff').click();await page.locator('#discard-yes').click();
 await expect.poll(()=>page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='terminal_write').map((x:any)=>x.a.data).join(''))).toContain('Only this reviewed context');
 expect(await page.evaluate(()=>(window as any).calls.filter((x:any)=>x.c==='terminal_write').map((x:any)=>x.a.data).join(''))).not.toContain('NEW PRIVATE');
});

test('maximum authored handoff survives loading saved recovery',async({page})=>{
 await workspace(page);await page.evaluate(()=>localStorage.setItem('mock-checkpoints',JSON.stringify([{id:123,workspace:'C:\\fixture',label:'Old Claude',provider:'claude',updated:Date.now(),screen:'snapshot',summary:'G'+'x'.repeat(31998)+'Z',cleanupConfirmed:true}])));
 await page.locator('#terminal-handoff').click();const value=await page.getByLabel('Handoff preview').inputValue();expect(value).toContain('G'+'x'.repeat(31998)+'Z');
});


test('native invalid JSON errors offer archive and permit new checkpoints afterwards',async({page})=>{
 await workspace(page);await page.evaluate(()=>{(window as any).badCheckpoints=true;});
 await page.locator('#terminal-handoff').click();await expect(page.locator('#discard-yes')).toBeVisible();await page.locator('#discard-yes').click();
 await expect(page.locator('#notice')).toContainText('Original checkpoints archived');expect(await page.evaluate(()=>(window as any).archived)).toBe(true);
 await selectProfile(page,'claude');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.locator('#terminal-handoff').click();await expect(page.getByLabel('Handoff preview')).toHaveValue(/claude ready/);
});

for(const [width,height] of [[1920,1080],[1366,768],[900,640],[595,930]])test(`checkpoint dialog fits ${width}x${height} with long recovery and account labels`,async({page})=>{
 await page.setViewportSize({width,height});await workspace(page);
 await page.evaluate(()=>{const label='Codex Pro '+('long-account-'.repeat(20));localStorage.setItem('mock-checkpoints',JSON.stringify([{id:1,workspace:'C:\\fixture',label,provider:'codex',updated:Date.now(),screen:'resume picker\n'+('\n'.repeat(50))+'enter resume esc exit',cleanupConfirmed:true}]));});
 await page.locator('#terminal-handoff').click();const dialog=page.getByRole('dialog',{name:'Checkpoint / Switch AI'});
 await expect(dialog.locator('.checkpoint-kind')).toContainText('no agent-authored handoff');
 const fit=await dialog.evaluate(e=>{const r=e.getBoundingClientRect(),body=e.querySelector('.ax-dialog-body')!;return {fits:r.left>=0&&r.right<=innerWidth&&r.top>=0&&r.bottom<=innerHeight,noDialogOverflow:e.scrollWidth<=e.clientWidth+1,noBodyOverflow:body.scrollWidth<=body.clientWidth+1,previewTop:e.querySelector('textarea')!.scrollTop};});
 expect(fit).toEqual({fits:true,noDialogOverflow:true,noBodyOverflow:true,previewTop:0});
 for(const id of ['handoff-cancel','handoff-copy','handoff-delete','handoff-switch'])await expect(page.locator('#'+id)).toBeInViewport({ratio:1});
 if(width===900)await page.screenshot({path:'docs/validation/ax061-checkpoint-900.png'});
 if(width===595)await page.screenshot({path:'docs/validation/ax061-checkpoint-595.png'});
});


test('live checkpoint dialog keeps peer labels, checkboxes and error actions inside the minimum window',async({page})=>{
 await page.setViewportSize({width:900,height:640});await workspace(page);await selectProfile(page,'codex');await page.locator('#start-terminal').click();await expect(page.locator('#session-state')).toHaveText('Running');
 await page.evaluate(()=>{const w=window as any;const name='Peer account '+('long-label-'.repeat(35));w.accounts=[{id:'peer',name,provider:'claude',runtime:'native'}];w.bridgeTools={handoff:null,peers:[{id:'peer',name,provider:'claude'}],approvedPeers:[]};w.stopWarning='Cleanup could not be confirmed. '+('Review the stopped session. '.repeat(5));});
 await page.locator('#terminal-handoff').click();const dialog=page.getByRole('dialog',{name:'Checkpoint / Switch AI'});
 await dialog.locator('summary').click();await page.locator('#handoff-switch').click();await expect(dialog.locator('.ax-dialog-error')).toBeVisible();
 const fit=await dialog.evaluate(e=>{const body=e.querySelector('.ax-dialog-body')!;return e.scrollWidth<=e.clientWidth+1&&body.scrollWidth<=body.clientWidth+1;});expect(fit).toBe(true);
 for(const id of ['handoff-cancel','handoff-copy','handoff-delete','handoff-switch'])await expect(page.locator('#'+id)).toBeInViewport({ratio:1});
 await page.screenshot({path:'docs/validation/ax061-checkpoint-live-error.png'});
});
