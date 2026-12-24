import {action} from './actions';
import { test, expect, type Page } from '@playwright/test';
async function setup(page: Page) {
  await page.addInitScript(() => {
    const w = window as any; w.isTauri = true; w.calls = []; w.files = {
      'hello.ts': 'const greeting = "hello";\n', 'notes.md': '# Workspace\n\nA **useful** editor.\n',
      'page.html': '<h1>Preview works</h1><script>parent.pwned=1</script><img src="https://blocked.invalid/image.png"><a href="https://blocked.invalid/">escape</a>',
      'data.json': '{"answer":42}', 'data.csv': 'name,value\n"one,two",3', 'bom.txt': '\uFEFFone\r\ntwo\r\n',
    };
    w.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'main' } }, callbacks: new Map(), next: 0,
      transformCallback(fn: any) { const id = ++this.next; this.callbacks.set(id, fn); return id; },
      unregisterCallback(id: number) { this.callbacks.delete(id); },
      async invoke(command: string, args: any) {
        w.calls.push({ command, args });
        if(command==='read_recovery')return {text:''};
        if(command==='write_recovery'||command==='watch_workspace')return;
        if (command === 'plugin:event|listen') { if (args.event === 'tauri://close-requested') w.closeCallback = this.callbacks.get(args.handler); return 1; }
        if (command === 'plugin:window|destroy') { if (w.destroyFails) throw new Error('destroy failed'); w.destroyed = true; return; }
        if (command === 'plugin:dialog|open' || command === 'open_workspace') return 'C:\\fixture';
        if (command === 'git_changes') return [];
        if (command === 'list_directory') return { entries: Object.keys(w.files).map(path => ({ path, name: path, directory: false })), truncated: false };
        if (command === 'read_document') return { path: args.path, text: w.files[args.path] };
        if (command === 'read_file') return w.files[args.path];
        if (command === 'save_file') {
          if (w.holdSave) await new Promise(resolve => { w.releaseSave = resolve; });
          if (w.files[args.path] !== args.expected) throw new Error('File changed on disk. Nothing was saved.');
          w.files[args.path] = args.text; return w.saveWarning || null;
        }
        throw new Error(`Unexpected command ${command}`);
      },
    };
  });
  await page.goto('/'); await page.locator('#welcome-open').click();
}
async function openFile(page: Page, path: string) { await page.locator(`#file-list button[title="${path}"]`).click(); await expect(page.locator('#source-title')).toHaveText(path); }
async function append(page: Page, text: string) { await page.locator('.cm-content').click(); await page.keyboard.press('Control+End'); await page.keyboard.insertText(text); }

test('tabs retain edits and undo; saved snapshots keep later typing dirty', async ({ page }) => {
  await setup(page); await openFile(page, 'hello.ts'); await append(page, '// first');
  await openFile(page, 'notes.md'); await page.getByRole('tab', { name: 'hello.ts ●', exact: true }).click();
  await expect(page.locator('.cm-content')).toContainText('// first');
  await page.keyboard.press('Control+z'); await expect(page.getByRole('tab', { name: 'hello.ts', exact: true })).toBeVisible();
  await append(page, '// saved'); await page.evaluate(() => { (window as any).holdSave = true; });
  await page.keyboard.press('Control+s'); await expect.poll(() => page.evaluate(() => !!(window as any).releaseSave)).toBe(true);
  await append(page, ' and later'); await page.evaluate(() => { (window as any).releaseSave(); });
  await expect(page.locator('#notice')).toHaveText('Saved hello.ts'); await expect(page.getByRole('tab', { name: 'hello.ts ●', exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window as any).files['hello.ts'])).toContain('// saved');
  expect(await page.evaluate(() => (window as any).files['hello.ts'])).not.toContain('and later');
  expect(await page.evaluate(() => (window as any).calls.find((c: any) => c.command === 'save_file').args.workspaceRoot)).toBe('C:\\fixture');
  await page.evaluate(() => { (window as any).holdSave = false; }); await page.keyboard.press('Control+s');
  await expect(page.getByRole('tab', { name: 'hello.ts', exact: true })).toBeVisible();
});

test('external conflict and refresh preserve edits; dirty workspace switch is blocked', async ({ page }) => {
  await setup(page); await openFile(page, 'hello.ts'); await append(page, '// mine');
  await page.evaluate(() => { (window as any).files['hello.ts'] = '// agent'; });
  await page.keyboard.press('Control+s'); await expect(page.locator('#notice')).toContainText('Nothing was saved');
  await page.locator('#explorer-options-toggle').click();await page.locator('#refresh').click(); await expect(page.locator('.cm-content')).toContainText('// mine');
  await action(page,'open-workspace'); await expect(page.locator('#leave-dialog')).toContainText('hello.ts has unsaved changes'); await page.locator('#leave-cancel').click();
  await page.getByRole('button', { name: 'Close hello.ts', exact: true }).click(); await page.locator('#discard-no').click();
  await expect(page.locator('.cm-content')).toContainText('// mine');
});

test('native close cancellation, failed destruction and save-all preserve work', async ({ page }) => {
  await setup(page); await openFile(page, 'hello.ts'); await append(page, '// mine');
  const close = () => page.evaluate(() => { void (window as any).closeCallback({ event: 'tauri://close-requested', id: 1, payload: null }); });
  await close(); await expect(page.locator('#close-dialog')).toBeVisible(); await page.locator('#close-cancel').click();
  // Dialog close is dispatched in a later browser task; model separate native close requests.
  await page.waitForTimeout(100);
  expect(await page.evaluate(() => !!(window as any).destroyed)).toBe(false);
  await page.evaluate(() => { (window as any).destroyFails = true; });
  await close(); await page.locator('#close-discard').click(); await expect(page.locator('#notice')).toContainText('destroy failed');
  await append(page, ' still here'); await page.evaluate(() => { (window as any).destroyFails = false; });
  await close(); await page.locator('#close-save').click(); await expect.poll(() => page.evaluate(() => !!(window as any).destroyed)).toBe(true);
  expect(await page.evaluate(() => (window as any).files['hello.ts'])).toContain('still here');
});

test('BOM and CRLF survive editing with LF paste', async ({ page }) => {
  await setup(page); await openFile(page, 'bom.txt'); await append(page, 'three\nfour'); await page.keyboard.press('Control+s');
  await expect(page.locator('#notice')).toContainText('Saved bom.txt');
  expect(await page.evaluate(() => (window as any).files['bom.txt'])).toBe('\uFEFFone\r\ntwo\r\nthree\r\nfour');
});

test('static Markdown HTML JSON and CSV previews isolate scripts and network', async ({ page }) => {
  const remote: string[] = []; page.on('request', r => { if (r.url().includes('blocked.invalid')) remote.push(r.url()); });
  await setup(page); await openFile(page, 'notes.md'); await page.locator('#preview-file').click();
  await expect(page.frameLocator('#preview-frame').getByRole('heading', { name: 'Workspace' })).toBeVisible();
  await openFile(page, 'page.html'); await expect(page.frameLocator('#preview-frame').getByRole('heading', { name: 'Preview works' })).toBeVisible();
  await expect(page.frameLocator('#preview-frame').locator('script')).toHaveCount(0);
  await expect(page.frameLocator('#preview-frame').locator('a')).not.toHaveAttribute('href');
  expect(await page.evaluate(() => (window as any).pwned)).toBeUndefined(); expect(remote).toEqual([]);
  await openFile(page, 'data.json'); await expect(page.frameLocator('#preview-frame').locator('pre')).toContainText('"answer": 42');
  await openFile(page, 'data.csv'); await expect(page.frameLocator('#preview-frame').locator('td').nth(2)).toHaveText('one,two');
  await page.screenshot({ path: 'test-results/editor-preview.png' });
});

test('real workbench splitters, toggles and quick open work together', async ({ page }) => {
  await setup(page); const handle = page.locator('#sidebar-resize'); const initial = await page.locator('#sidebar').evaluate(e => e.clientWidth);
  await handle.focus(); await page.keyboard.press('ArrowRight');
  expect(await page.locator('#sidebar').evaluate(e => e.clientWidth)).toBeGreaterThan(initial);
  await page.keyboard.press('Control+b'); await expect(page.locator('#sidebar')).toBeHidden();
  await page.keyboard.press('Control+b'); await expect(page.locator('#sidebar')).toBeVisible();
  await page.keyboard.press('Control+p'); await page.locator('#quick-input').fill('notes'); await page.keyboard.press('Enter');
  await expect(page.locator('#source-title')).toHaveText('notes.md');
  await page.keyboard.press('Control+j'); await expect(page.locator('#terminal-panel')).toBeHidden();
  await page.setViewportSize({ width: 900, height: 640 }); await expect(page.locator('#source')).toBeInViewport();
});
