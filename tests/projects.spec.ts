import {test,expect,type Page} from '@playwright/test';
import {action} from './actions';
import {boot,calls,say,opened} from './shell-fixture';

test('F10 opens every AI account once, side by side, and skips those already open',async({page})=>{
 await opened(page);await page.keyboard.press('F10');
 await expect(page.locator('.terminal-pane')).toHaveCount(4);await expect(page.locator('#terminal')).toHaveAttribute('data-split','grid');
 expect((await calls(page,'start_terminal')).map(a=>a.accountId)).toEqual(['c1','c2','x1','x2']);
 await page.locator('#launch-ais').click();await expect(page.locator('#notice')).toContainText('already open');expect(await calls(page,'start_terminal')).toHaveLength(4);
});
test('launch without accounts starts one Claude and one Codex; the choice can be changed',async({page})=>{
 await opened(page,{accounts:0});await page.keyboard.press('F10');await expect(page.locator('.terminal-pane')).toHaveCount(2);
 expect((await calls(page,'start_terminal')).map(a=>a.profile)).toEqual(['claude','codex']);
 await action(page,'launch-choose');await page.locator('.launch-choices label',{hasText:'Codex'}).locator('input').uncheck();await page.locator('#launch-save').click();
 expect(await page.evaluate(()=>localStorage.getItem('ax.launch.v1'))).toBe('["claude"]');
});
test('switching a busy project offers a new window and leaves its terminals alone',async({page})=>{
 await opened(page,{accounts:1});await page.keyboard.press('F10');await expect(page.locator('.pane-status')).toHaveText('Ready');
 await page.evaluate(()=>{(window as any).pick='C:\\other';});await action(page,'open-workspace');
 await expect(page.locator('#leave-dialog')).toContainText('Claude One will stop');await page.locator('#leave-window').click();
 await expect.poll(()=>calls(page,'open_window')).toEqual([{path:'C:\\other'}]);expect(await calls(page,'stop_terminal')).toHaveLength(0);await expect(page.locator('#workspace-name')).toContainText('fixture');
 await action(page,'open-workspace');await page.locator('#leave-here').click();await expect(page.locator('#workspace-name')).toContainText('other');
 await expect(page.locator('.terminal-pane')).toHaveCount(0);expect(await calls(page,'stop_terminal')).toHaveLength(1);
});
test('close project stops terminals, clears the window and forgets its snapshot',async({page})=>{
 await opened(page,{accounts:1});await page.keyboard.press('F10');await expect(page.locator('.pane-status')).toHaveText('Ready');
 await action(page,'close-project');await page.locator('#leave-cancel').click();await expect(page.locator('.terminal-pane')).toHaveCount(1);
 await action(page,'close-project');await page.locator('#leave-here').click();
 await expect(page.locator('#workspace-name')).toContainText('No folder open');await expect(page.locator('.terminal-pane')).toHaveCount(0);await expect(page.locator('.tree-row')).toHaveCount(0);await expect(page.locator('#directory-path')).toBeEmpty();
 expect(await calls(page,'close_workspace')).toHaveLength(1);await page.waitForTimeout(700);expect(await page.evaluate(()=>(window as any).recovery)).toBe('');
 await expect(page.locator('.recent-project').first()).toContainText('fixture');
});
test('a terminal that does not stop keeps the project open and visible',async({page})=>{
 await opened(page,{accounts:1});await page.keyboard.press('F10');await expect(page.locator('.pane-status')).toHaveText('Ready');await page.evaluate(()=>{(window as any).failStop=true;});
 await action(page,'close-project');await page.locator('#leave-here').click();await expect(page.locator('#leave-dialog [role=alert]')).toContainText('could not be stopped');
 await page.locator('#leave-cancel').click();await expect(page.locator('.terminal-pane')).toHaveCount(1);expect(await calls(page,'close_workspace')).toHaveLength(0);
});
const drafts=(dirty:boolean)=>JSON.stringify({version:1,root:'C:\\old',active:'',tabs:[{path:'a.ts',baseline:'x',text:'mine',dirty}]});
test('a window opened for a project goes straight to it but never skips unsaved drafts',async({page,context})=>{
 await boot(page,{startup:'C:\\asked',recovery:drafts(false)});await expect(page.locator('#workspace-name')).toContainText('asked');await expect(page.locator('#restore-dialog')).not.toBeVisible();
 const second=await context.newPage();await boot(second,{startup:'C:\\asked',recovery:drafts(true)});await expect(second.locator('#restore-dialog')).toBeVisible();expect(await calls(second,'open_workspace')).toHaveLength(0);
});
test('recent projects open from the welcome page; a missing folder is dropped',async({page})=>{
 await boot(page);await page.evaluate(()=>{(window as any).failOpen=true;});await page.locator('.recent-project').click();await expect(page.locator('#notice')).toContainText('no longer exists');await expect(page.locator('.recent-project')).toHaveCount(0);
});
test('review shows both sides, counts and lets each file be accepted or reverted',async({page})=>{
 await opened(page);await page.keyboard.press('F7');await expect(page.locator('#review-bar')).toBeVisible();await expect(page.locator('#review-stats')).toHaveText('+2−1');
 await expect(page.locator('.cm-deletedChunk')).toContainText('const a = 0;');
 const left=(selector:string)=>page.locator(selector).first().evaluate(e=>{const r=document.createRange();r.selectNodeContents(e);return Math.round(r.getBoundingClientRect().left);});expect(await left('.cm-deletedLine')).toBe(await left('.cm-line'));await expect(page.locator('#review-position')).toContainText('file 1 of 2');
 await page.locator('#review-stage').click();await expect(page.locator('#source-title')).toContainText('b.ts');expect((await calls(page,'git_stage'))[0]).toMatchObject({path:'a.ts',staged:true,reviewed:'seen:const a = 1;\nconst b = 2;\n'});
 await page.locator('#review-revert').click();await expect(page.locator('#discard-description')).toContainText('.lean-ide-trash');await page.locator('#discard-no').click();expect(await calls(page,'git_revert')).toHaveLength(0);
 await page.locator('#review-revert').click();await page.locator('#discard-yes').click();await expect(page.locator('.toast')).toContainText('Reverted b.ts');expect((await calls(page,'git_revert'))[0]).toMatchObject({path:'b.ts',expected:'seen:let x = 1;\n'});
});
test('an AI edit made during a review updates it instead of being reverted blindly',async({page})=>{
 await opened(page);await page.keyboard.press('F7');await expect(page.locator('#review-stats')).toHaveText('+2−1');
 await page.evaluate(()=>{(window as any).disk['a.ts']='const a = 9;\n';});await page.locator('#review-revert').click();await page.locator('#discard-yes').click();
 await expect(page.locator('#notice')).toContainText('changed after you opened');expect(await page.evaluate(()=>(window as any).disk['a.ts'])).toBe('const a = 9;\n');
});
test('status shows which AI needs you and F8 goes there',async({page})=>{
 await opened(page,{accounts:2});await page.keyboard.press('F10');await expect(page.locator('.pane-status')).toHaveText(['Ready','Ready']);
 await say(page,0,'Do you want to proceed?\r\nenter to confirm · esc to cancel');await expect(page.locator('.pane-status').first()).toHaveText('Needs you');await expect(page.locator('#status-ai')).toContainText('1 needs you');
 await page.keyboard.press('F8');await expect(page.locator('.terminal-pane').first()).toHaveClass(/active/);
 await page.keyboard.press('F6');await expect(page.locator('.terminal-pane:visible')).toHaveCount(1);await page.keyboard.press('F6');await expect(page.locator('.terminal-pane:visible')).toHaveCount(2);
});
test('Ctrl+L sends the selection without submitting, and never into a question',async({page})=>{
 await opened(page,{accounts:2});await page.keyboard.press('F10');await expect(page.locator('.pane-status')).toHaveText(['Ready','Ready']);await say(page,1,'enter to confirm · esc to cancel');await expect(page.locator('.pane-status').nth(1)).toHaveText('Needs you');
 await page.keyboard.press('Control+Shift+P');await page.keyboard.press('Escape');await page.locator('#maximize-terminals').click();await page.getByRole('treeitem',{name:'a.ts',exact:true}).click();await page.locator('.cm-line').first().click();
 await page.keyboard.press('Home');await page.keyboard.press('Shift+End');await expect(page.locator('#send-selection')).toBeVisible();await page.keyboard.press('Control+l');
 await expect(page.locator('.palette-row')).toHaveCount(2);await page.keyboard.press('Enter');
 await expect.poll(async()=>(await calls(page,'terminal_write')).map(a=>a.data).join('')).toContain('a.ts:1\r```\rconst a = 1;\r```');expect((await calls(page,'terminal_write')).map(a=>a.data).join('')).toMatch(/\x1b\[201~$/);
 const before=(await calls(page,'terminal_write')).length;await page.locator('.cm-line').first().click();await page.keyboard.press('Control+l');await page.locator('.palette-row').nth(1).click();
 await expect(page.locator('#notice')).toContainText('asking you a question');expect(await calls(page,'terminal_write')).toHaveLength(before);
});
test('palette runs commands by keyboard and explains unavailable ones',async({page})=>{
 await boot(page);await page.keyboard.press('Control+Shift+P');await page.keyboard.type('close proj');await page.keyboard.press('Enter');await expect(page.locator('#notice')).toContainText('Open a project first');await page.keyboard.press('Escape');
 await page.keyboard.press('F9');await expect(page.locator('.palette-group')).toHaveText(['Projects']);await page.keyboard.type('new window');await page.keyboard.press('Enter');await expect.poll(()=>calls(page,'open_window')).toHaveLength(1);
});
for(const height of [640,700,760,900])test(`welcome never scrolls or clips its button at ${height}px`,async({page})=>{
 await page.setViewportSize({width:900,height});await opened(page);
 const box=await page.evaluate(()=>{const w=document.querySelector('#welcome')!,b=document.querySelector('#welcome-open')!.getBoundingClientRect(),r=w.getBoundingClientRect();return{style:getComputedStyle(w).overflowY,inside:b.top>=r.top&&b.bottom<=r.bottom,bar:document.querySelector('.topbar')!.scrollWidth<=innerWidth};});
 expect(box).toEqual({style:'hidden',inside:true,bar:true});
});
test('window buttons drive the native window',async({page})=>{
 await boot(page);await page.locator('#window-minimize').click();await page.locator('#window-maximize').click();
 const names=await page.evaluate(()=>(window as any).calls.map((x:any)=>x.c));expect(names).toContain('plugin:window|minimize');expect(names).toContain('plugin:window|toggle_maximize');
});
test('drafts left by a window that crashed are offered on the next start',async({page})=>{
 await boot(page,{abandoned:1});await expect(page.locator('.toast')).toContainText('unsaved drafts');await page.locator('.toast').getByText('Recover').click();
 await expect.poll(()=>calls(page,'open_window')).toEqual([{recover:true}]);
});
async function edit(page:Page,text:string){await page.getByRole('treeitem',{name:'a.ts',exact:true}).click();await page.locator('.cm-line').first().click();await page.keyboard.press('Control+Home');await page.keyboard.type(text);await expect(page.locator('.source-tab,[role=tab]').filter({hasText:'a.ts'}).first()).toBeVisible();}
test('save all and close really saves before closing',async({page})=>{
 await opened(page);await edit(page,'// mine ');await action(page,'close-project');await expect(page.locator('#leave-dialog')).toContainText('a.ts has unsaved changes');await page.locator('#leave-here').click();
 await expect(page.locator('#workspace-name')).toContainText('No folder open');expect(await page.evaluate(()=>(window as any).disk['a.ts'])).toBe('// mine const a = 1;\nconst b = 2;\n');
});
test('discard and open here drops the edit and never writes it',async({page})=>{
 await opened(page);await edit(page,'// mine ');await page.evaluate(()=>{(window as any).pick='C:\\other';});await action(page,'open-workspace');await page.locator('#leave-discard').click();
 await expect(page.locator('#workspace-name')).toContainText('other');expect(await calls(page,'save_file')).toHaveLength(0);
});
test('a slow draft snapshot cannot come back after the project is closed',async({page})=>{
 await opened(page);await page.evaluate(()=>{(window as any).slowRecovery=true;});await edit(page,'// mine ');await expect.poll(async()=>(await calls(page,'write_recovery')).length).toBeGreaterThan(0);
 await action(page,'close-project');await page.locator('#leave-discard').click();await expect(page.locator('#notice')).toHaveText('Project closed.');await page.waitForTimeout(900);expect(await page.evaluate(()=>(window as any).recovery)).toBe('');
});
test('nothing can be typed while a project is closing',async({page})=>{
 await opened(page);await edit(page,'');await page.evaluate(()=>{(window as any).slowClose=true;});await action(page,'close-project');await expect(page.locator('#source')).toHaveJSProperty('inert',true);
 await expect(page.locator('#workspace-name')).toContainText('No folder open');await expect(page.locator('#source')).toHaveJSProperty('inert',false);
});
test('a project cannot be switched halfway through launching AIs',async({page})=>{
 await opened(page);await page.evaluate(()=>{(window as any).slowStart=true;});await page.keyboard.press('F10');await expect(page.locator('.terminal-pane')).toHaveCount(1);await action(page,'close-project');
 await expect(page.locator('#notice')).toContainText(/Wait for/);await expect(page.locator('.terminal-pane')).toHaveCount(4);await expect(page.locator('#workspace-name')).toContainText('fixture');
});
test('Accept refuses content that changed after the review and shows the new version',async({page})=>{
 await opened(page);await page.keyboard.press('F7');await expect(page.locator('#review-stats')).toHaveText('+2−1');await page.evaluate(()=>{(window as any).disk['a.ts']='const a = 9;\n';});
 await page.locator('#review-stage').click();await expect(page.locator('#notice')).toContainText('changed after you opened');await expect(page.locator('#review-stats')).toHaveText('+1−1');expect(await page.evaluate(()=>(window as any).staged.size)).toBe(0);
});
test('code is copied, not inserted, when no message box is visible',async({page,context})=>{
 await context.grantPermissions(['clipboard-read','clipboard-write']);await opened(page,{accounts:1});await page.keyboard.press('F10');await expect(page.locator('.pane-status')).toHaveText('Ready');
 await say(page,0,'\x1b[2J\x1b[HSome new kind of prompt');await page.locator('#maximize-terminals').click();await edit(page,'');await page.keyboard.press('Control+l');
 await expect(page.locator('#notice')).toContainText('on your clipboard');expect(await calls(page,'terminal_write')).toHaveLength(0);expect(await page.evaluate(()=>navigator.clipboard.readText())).toContain('a.ts');
});
test('F10 pressed while a project is still loading launches once it is ready',async({page})=>{
 await boot(page);await page.evaluate(()=>{(window as any).slowChanges=true;});await page.locator('#welcome-open').click();await expect(page.locator('#workspace-name')).toContainText('fixture');
 await page.keyboard.press('F10');await page.keyboard.press('F10');await expect(page.locator('.terminal-pane')).toHaveCount(4);expect(await calls(page,'start_terminal')).toHaveLength(4);
});
test('F10 pressed before the folder has opened follows the new project, and does nothing if that fails',async({page})=>{
 await opened(page,{accounts:1});await page.evaluate(()=>{const w=window as any;w.slowOpen=true;w.pick='C:\\other';});
 await action(page,'open-workspace');await page.keyboard.press('F10');await expect(page.locator('#notice')).toContainText('when the project is ready');expect(await calls(page,'start_terminal')).toHaveLength(0);
 await expect(page.locator('#workspace-name')).toContainText('other');await expect(page.locator('.terminal-pane')).toHaveCount(1);await expect(page.locator('.pane-status')).toHaveText('Ready');
 await page.evaluate(()=>{(window as any).failOpen=true;(window as any).pick='C:\\gone';});await action(page,'open-workspace');await page.locator('#leave-here').click();await expect(page.locator('#leave-dialog')).toHaveCount(0);await page.keyboard.press('F10');
 await expect(page.locator('#notice')).toContainText('no longer exists');await page.waitForTimeout(300);expect(await calls(page,'start_terminal')).toHaveLength(1);
});
