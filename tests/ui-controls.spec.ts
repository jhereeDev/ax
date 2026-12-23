import {action} from './actions';
import { test, expect, type Page } from '@playwright/test';
async function boot(page: Page, init: object = {}) {
  await page.addInitScript(cfg => {
    const w = window as any; w.isTauri = true; w.calls = []; w.destroyed = 0; w.next = 0; w.cbs = {}; w.listeners = {}; w.disk = { 'a.ts': 'let a = 1;\n' + 'x;\n'.repeat(400), 'b.ts': 'b\n', 'n.md': '# Disk\n' };
    w.dead = false; w.failRecovery = false; w.recovery = ''; Object.assign(w, cfg);
    w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    w.__TAURI_INTERNALS__ = { metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
      transformCallback(cb: any) { w.cbs[++w.next] = cb; return w.next; }, unregisterCallback() {},
      async invoke(c: string, a: any) {
        w.calls.push(c); const gone = () => { if (w.dead) throw 'The WSL connection is closed.'; };
        switch (c) {
          case 'plugin:event|listen': w.listeners[a.event] = w.cbs[a.handler]; return 1;
          case 'plugin:event|unlisten': return;
          case 'plugin:window|destroy': w.destroyed++; return;
          case 'plugin:dialog|open': return w.pick ?? 'C:\\fixture';
          case 'windows_build_number': return 22631;
          case 'write_settings': w.savedSettings=a.text;return {text:a.text};
          case 'read_settings': if(w.savedSettings)return {text:w.savedSettings};return { path: 'C:\\s.json', text: JSON.stringify({ version: 1, terminal: { scrollback: 3000, maxSessions: 8, profiles: [{ id: 'cmd', label: 'Cmd', command: 'cmd', args: [] }] }, language: { enabled: false, command: 'tsc', args: [] } }) };
          case 'read_recovery': return { text: w.recovery };
          case 'write_recovery': if (w.failRecovery) throw 'Access is denied. (os error 5)'; w.recovery = a.text; return;
          case 'archive_user_file': return null;
          case 'list_wsl_distributions': return ['archlinux'];
          case 'open_workspace': w.opened = (w.opened ?? 0) + 1; if (w.hangOpen) return new Promise(() => {}); w.dead = false; return a.path;
          case 'git_changes': gone(); return [];
          case 'list_directory': gone(); return { entries: Object.keys(w.disk).map(name => ({ name, path: name, directory: false })), truncated: false };
          case 'read_document': gone(); return { path: a.path, text: w.disk[a.path] };
          case 'read_file': gone(); return w.disk[a.path];
          case 'create_entry': if (a.path in w.disk) throw 'This path already exists.'; w.disk[a.path] = ''; return;
          case 'save_file': gone(); if (w.failSave) throw 'No space left on device.'; if (w.disk[a.path] !== a.expected) throw 'changed on disk'; w.disk[a.path] = a.text; return null;
          case 'watch_workspace': return;
          default: throw 'unexpected ' + c;
        }
      } };
  }, init);
  await page.goto('/');
}
const close = (page: Page) => page.evaluate(() => { const w = window as any; w.listeners['tauri://close-requested']({ event: 'tauri://close-requested', id: 1, payload: null }); });
const edit = async (page: Page, text: string) => { await page.locator('.cm-content').click(); await page.keyboard.press('Control+Home'); await page.keyboard.insertText(text); };
const get = (page: Page, n: string) => page.evaluate(k => (window as any)[k], n);
async function wsl(page: Page) { await action(page,'open-wsl'); await expect(page.locator('#wsl-open')).toBeEnabled(); await page.locator('#wsl-path').fill('/home/me/p'); await page.locator('#wsl-open').click(); await expect(page.locator('#workspace-name')).toHaveAttribute('title',/^wsl:/); }

test('menus stay compact and support keyboard navigation and Escape',async({page})=>{
 await boot(page);await page.setViewportSize({width:900,height:640});
 await expect(page.locator('#open-workspace')).not.toBeVisible();await expect(page.locator('#save-as')).not.toBeVisible();
 await page.locator('#file-actions-toggle').focus();await page.keyboard.press('ArrowDown');await expect(page.locator('#new-window')).toBeFocused();await page.keyboard.press('Escape');await expect(page.locator('#open-workspace')).not.toBeVisible();await expect(page.locator('#file-actions-toggle')).toBeFocused();
 await page.locator('#view-actions-toggle').click();await expect(page.locator('#viewer-only')).toBeVisible();await page.locator('#welcome').click();await expect(page.locator('#viewer-only')).not.toBeVisible();
 expect(await page.locator('.topbar').evaluate(e=>e.scrollWidth<=e.clientWidth)).toBe(true);
});
test('Vim setting persists and :w uses guarded application save',async({page})=>{
 await boot(page);await action(page,'open-workspace');await page.locator('#file-list button[title="b.ts"]').click();
 await action(page,'vim-mode');await expect(page.locator('#vim-mode')).toHaveAttribute('aria-pressed','true');
 expect(JSON.parse(await get(page,'savedSettings')).editor.vimMode).toBe(true);
 await page.locator('#source .cm-content').click();await page.keyboard.press('Escape');await page.keyboard.type('gg0');await page.keyboard.type('iDRAFT');await page.keyboard.press('Escape');await page.keyboard.type(':w');await page.keyboard.press('Enter');await expect.poll(()=>page.evaluate(()=>(window as any).disk['b.ts'])).toMatch(/^DRAFT/);
 await page.keyboard.type('u');await expect(page.locator('#source .cm-content')).not.toContainText('DRAFT');await page.keyboard.press('Control+r');await expect(page.locator('#source .cm-content')).toContainText('DRAFT');
 await page.keyboard.type('iNEW');await page.keyboard.press('Escape');await page.evaluate(()=>{(window as any).disk['b.ts']='external';});await page.keyboard.type(':w');await page.keyboard.press('Enter');await expect(page.locator('#notice')).toContainText('changed on disk');expect(await page.evaluate(()=>(window as any).disk['b.ts'])).toBe('external');
 await action(page,'vim-mode');await expect(page.locator('#vim-mode')).toHaveAttribute('aria-pressed','false');await page.locator('#source .cm-content').click();await page.keyboard.press('Control+End');await page.keyboard.type('normal typing');await expect(page.locator('#source .cm-content')).toContainText('normal typing');
});

for(const key of [{key:'R',code:'KeyR',ctrlKey:true,shiftKey:true},{key:'F5',code:'F5',ctrlKey:true}])test('Vim blocks browser reload '+key.code,async({page})=>{
 await boot(page);await action(page,'open-workspace');await page.locator('#file-list button[title="b.ts"]').click();await action(page,'vim-mode');await page.locator('#source .cm-content').click();
 for(const insert of [false,true]){if(insert)await page.keyboard.press('i');expect(await page.evaluate(init=>{const e=new KeyboardEvent('keydown',{...init,bubbles:true,cancelable:true});document.activeElement!.dispatchEvent(e);return e.defaultPrevented;},key)).toBe(true);}
});
for(const command of [':w!',':w other.ts'])test('unsupported Vim write reports failure '+command,async({page})=>{
 await boot(page);await action(page,'open-workspace');await page.locator('#file-list button[title="b.ts"]').click();await action(page,'vim-mode');await page.locator('#source .cm-content').click();await page.keyboard.type('gg0iDRAFT');await page.keyboard.press('Escape');await page.keyboard.type(command);await page.keyboard.press('Enter');await expect(page.locator('#notice')).toContainText('Not saved');expect(await page.evaluate(()=>(window as any).disk['b.ts'])).toBe('b\n');
});
test('closing during reconnect preserves unsaved drafts',async({page})=>{
 await boot(page);await wsl(page);await page.locator('#file-list button[title="b.ts"]').click();await edit(page,'KEEP ');await page.evaluate(()=>{const w=window as any;w.dead=true;w.hangOpen=true;w.listeners['wsl-disconnected']({payload:{root:'wsl://archlinux/home/me/p',message:'closed'}});});await page.locator('#wsl-reconnect').click();await close(page);await expect(page.locator('#close-save')).toHaveText('Keep drafts and close');await page.locator('#close-save').click();await expect.poll(()=>get(page,'destroyed')).toBe(1);expect(await get(page,'recovery')).toContain('KEEP');
});

for(const reconnectResult of ['success','failure','none'])test('Keep drafts choice stays stable when reconnect is '+reconnectResult,async({page})=>{
 await boot(page);await wsl(page);await page.locator('#file-list button[title="b.ts"]').click();await edit(page,'KEEP ');
 await page.evaluate(()=>{const w=window as any;w.dead=true;w.listeners['wsl-disconnected']({payload:{root:'wsl://archlinux/home/me/p',message:'closed'}});const original=w.__TAURI_INTERNALS__.invoke;w.__TAURI_INTERNALS__.invoke=(c:string,a:any)=>c==='open_workspace'?new Promise((resolve,reject)=>{w.finishOpen=(okay:boolean)=>{if(okay){w.dead=false;resolve('wsl://archlinux/home/me/p');}else reject('connection failed');};}):original(c,a);});
 if(reconnectResult!=='none')await page.locator('#wsl-reconnect').click();await close(page);await expect(page.locator('#close-save')).toHaveText('Keep drafts and close');
 if(reconnectResult!=='none'){await page.evaluate(okay=>(window as any).finishOpen(okay),reconnectResult==='success');await expect(page.locator('#wsl-reconnect')).toBeEnabled();}
 await page.locator('#close-save').click();await expect.poll(()=>get(page,'destroyed')).toBe(1);expect(await get(page,'recovery')).toContain('KEEP');expect(await page.evaluate(()=>(window as any).disk['b.ts'])).toBe('b\n');expect((await get(page,'calls')).includes('save_file')).toBe(false);
});
