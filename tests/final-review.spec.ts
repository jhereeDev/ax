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
          case 'read_settings': return { path: 'C:\\s.json', text: JSON.stringify({ version: 1, terminal: { scrollback: 3000, maxSessions: 8, profiles: [{ id: 'cmd', label: 'Cmd', command: 'cmd', args: [] }] }, language: { enabled: false, command: 'tsc', args: [] } }) };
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

test('S1 after the WSL helper dies, a draft can still be saved by reopening', async ({ page }) => {
  await boot(page); await wsl(page); await page.locator('#file-list button[title="a.ts"]').click(); await edit(page, 'DRAFT ');
  await page.evaluate(() => { const w=window as any;w.dead = true;w.listeners['wsl-disconnected']({payload:{root:'wsl://archlinux/home/me/p',message:'The WSL connection is closed.'}}); });
  await page.keyboard.press('Control+s'); await expect(page.locator('#notice')).toContainText('closed');
  await expect(page.locator('#wsl-connection')).toContainText('disconnected');await page.locator('#wsl-reconnect').click();
  await expect(page.locator('#wsl-connection')).toBeHidden(); console.log('S1', await get(page, 'opened'), await page.locator('#wsl-error').textContent());
  expect(await get(page, 'opened')).toBe(2);await expect(page.locator('.cm-content')).toContainText('DRAFT');await page.keyboard.press('Control+s');await expect.poll(()=>page.evaluate(()=>(window as any).disk['a.ts'])).toMatch(/^DRAFT/);
});
test('S2 window closes with nothing to lose when the recovery file cannot be written', async ({ page }) => {
  await boot(page, { failRecovery: true }); await action(page,'open-workspace'); await page.locator('#file-list button[title="b.ts"]').click(); await expect(page.locator('.cm-content')).toBeVisible();
  await close(page); await page.waitForTimeout(400); console.log('S2', await page.locator('#notice').textContent()); expect(await get(page, 'destroyed')).toBe(1);
});
test('S3 window closes with Discard when the recovery file cannot be written', async ({ page }) => {
  await boot(page, { failRecovery: true }); await action(page,'open-workspace'); await page.locator('#file-list button[title="b.ts"]').click(); await edit(page, 'z');
  await close(page); await page.locator('#close-discard').click(); await page.waitForTimeout(400); console.log('S3', await page.locator('#notice').textContent()); expect(await get(page, 'destroyed')).toBe(1);
});
const snap = JSON.stringify({ version: 1, root: 'wsl://archlinux/home/me/p', active: '', tabs: [] });
test('S4 window closes while the restore question is open', async ({ page }) => {
  await boot(page, { recovery: snap }); await expect(page.locator('#restore-dialog')).toBeVisible(); await close(page); await page.waitForTimeout(400); console.log('S4', await page.locator('#notice').textContent()); expect(await get(page, 'destroyed')).toBe(1);expect(await get(page,'recovery')).toBe(snap);expect((await get(page,'calls')).includes('write_recovery')).toBe(false);
});
test('S5 window closes while a restore hangs', async ({ page }) => {
  await boot(page, { recovery: snap, hangOpen: true }); await page.locator('#restore-yes').click(); await close(page); await page.waitForTimeout(400); expect(await get(page, 'destroyed')).toBe(1);
});
test('S6 failed Save As can be retried to the same name', async ({ page }) => {
  await boot(page); await action(page,'open-workspace'); await page.locator('#file-list button[title="b.ts"]').click(); await edit(page, 'z');
  await page.evaluate(() => { (window as any).failSave = true; }); await action(page,'save-as'); await page.locator('#file-path-input').fill('copy.ts'); await page.locator('#file-dialog-submit').click(); await expect(page.locator('#file-dialog-error')).toContainText('space');
  await page.evaluate(() => { (window as any).failSave = false; }); await page.locator('#file-dialog-submit').click(); await page.waitForTimeout(300); console.log('S6', await page.locator('#file-dialog-error').textContent(), JSON.stringify(await page.evaluate(() => (window as any).disk['copy.ts']))); expect(await page.evaluate(() => (window as any).disk['copy.ts'])).toContain('z');
});
test('S7 Explorer viewer tells the user an unsaved version exists', async ({ page }) => {
  await boot(page); await action(page,'open-workspace'); await page.locator('#file-list button[title="n.md"]').click(); await edit(page, '# Draft\n\n');
  await page.locator('#file-list button[title="n.md"]').click({ button: 'right' }); await page.locator('#file-viewer').click(); await expect(page.locator('#viewer-frame')).toBeVisible();
  const h = await page.frameLocator('#viewer-frame').locator('h1').allTextContents(); const t = await page.locator('#media-title').textContent(); console.log('S7', h, t); expect(h.includes('Draft') || /unsaved|disk/i.test(t!)).toBe(true);
});
test('S8 viewer and close leave no source tab', async ({ page }) => {
  await boot(page); await action(page,'open-workspace'); await page.locator('#file-list button[title="n.md"]').click({ button: 'right' }); await page.locator('#file-viewer').click();
  await expect(page.frameLocator('#viewer-frame').locator('h1')).toHaveText('Disk'); await expect(page.locator('.editor-tab')).toHaveCount(0); await page.keyboard.press('Escape'); await expect(page.locator('#media-dialog')).toBeHidden(); await expect(page.locator('#viewer-frame')).toHaveCount(0);
});
test('S9 normal close saves and exits (control)', async ({ page }) => {
  await boot(page); await action(page,'open-workspace'); await page.locator('#file-list button[title="b.ts"]').click(); await edit(page, 'z');
  await close(page); await page.locator('#close-save').click(); await expect.poll(() => get(page, 'destroyed')).toBe(1); expect(await page.evaluate(() => (window as any).disk['b.ts'])).toBe('zb\n');
});

test('reconnect keeps conflict baseline and inactive drafts',async({page})=>{
 await boot(page);await wsl(page);await page.locator('#file-list button[title="a.ts"]').click();await edit(page,'DRAFT ');await page.locator('#file-list button[title="b.ts"]').click();await edit(page,'SECOND ');
 await page.evaluate(()=>{const w=window as any;w.dead=true;w.disk['a.ts']='external';w.listeners['wsl-disconnected']({payload:{root:'wsl://archlinux/home/me/p',message:'closed'}});});
 await page.locator('#wsl-reconnect').click();await expect(page.locator('#wsl-connection')).toBeHidden();await expect(page.locator('.editor-tab')).toHaveCount(2);await expect(page.locator('.cm-content')).toContainText('SECOND');
 await page.getByRole('tab',{name:/a.ts/}).click();await expect(page.locator('.cm-content')).toContainText('DRAFT');await page.keyboard.press('Control+s');await expect(page.locator('#notice')).toContainText('changed on disk');expect(await page.evaluate(()=>(window as any).disk['a.ts'])).toBe('external');
});
test('Save As retry refuses an externally changed destination',async({page})=>{
 await boot(page);await action(page,'open-workspace');await page.locator('#file-list button[title="b.ts"]').click();await edit(page,'draft');await page.evaluate(()=>{(window as any).failSave=true;});await action(page,'save-as');await page.locator('#file-path-input').fill('copy.ts');await page.locator('#file-dialog-submit').click();await expect(page.locator('#file-dialog-error')).toContainText('space');await page.evaluate(()=>{const w=window as any;w.failSave=false;w.disk['copy.ts']='external';});await page.locator('#file-dialog-submit').click();await expect(page.locator('#file-dialog-error')).toContainText('changed on disk');expect(await page.evaluate(()=>(window as any).disk['copy.ts'])).toBe('external');
});
