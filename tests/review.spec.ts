import {action} from './actions';
import { test, expect, type Page } from '@playwright/test';
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { homedir } from 'node:os';
const registries = [process.env.CARGO_HOME && join(process.env.CARGO_HOME, 'registry/src'), '.tools/cargo/registry/src', join(homedir(), '.cargo/registry/src')].filter((p): p is string => !!p && existsSync(p));
let pluginPath = process.env.PLUGIN;
for (const registry of registries) for (const source of readdirSync(registry)) {
  const root = join(registry, source); const match = readdirSync(root).find(n => n === 'tauri-plugin-dialog-2.9.0');
  if (match) pluginPath = join(root, match, 'src', 'init-iife.js');
}
if (!pluginPath) throw new Error('Fetch Cargo.lock dependencies before the real-dialog regression suite, or set PLUGIN to its init-iife.js');
const plugin = readFileSync(pluginPath, 'utf8');
const conf = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
async function boot(page: Page) {
  await page.addInitScript(() => {
    const w = window as any; w.isTauri = true; w.calls = []; w.disk = { 'a.md': '# Title\n\ntext\n', 'b.ts': 'let b = 1;\n' }; w.diff = 'diff v1\n';
    w.__TAURI_INTERNALS__ = { metadata: { currentWindow: { label: 'main' } }, callbacks: new Map(), next: 0,
      transformCallback(c: any) { const id = ++this.next; this.callbacks.set(id, c); return id; }, unregisterCallback() {},
      async invoke(c: string, a: any) { w.calls.push({ c, a });
        switch (c) {
          case 'plugin:dialog|open': case 'open_workspace': return 'C:\\fx';
          case 'plugin:event|listen': if (a.event === 'tauri://close-requested') w.closeId = a.handler; return 1;
          case 'plugin:dialog|message': return new Promise(() => {}); // user has not answered yet
          case 'plugin:window|destroy': w.destroyed = true; return;
          case 'list_directory': return { entries: Object.keys(w.disk).map(n => ({ name: n, path: n, directory: false })), truncated: false };
          case 'read_document': return { path: a.path, text: w.disk[a.path] };
          case 'read_file': return w.disk[a.path];
          case 'git_changes': return [{ path: 'b.ts', status: ' M' }];
          case 'git_diff': return w.diff;
          case 'save_file': if (w.disk[a.path] !== a.expected) throw 'File changed on disk'; w.disk[a.path] = a.text; return w.warn ?? null;
          case 'windows_build_number': return 22631;
          case 'start_terminal': case 'terminal_ack': case 'terminal_resize': case 'terminal_write': return;
          case 'read_recovery': return {text:''};
          case 'write_recovery': case 'watch_workspace': return;
          default: throw new Error('Unexpected ' + c);
        } } };
  });
  await page.addInitScript({ content: plugin });
  await page.goto('/'); await page.locator('#welcome-open').click();
  await expect(page.locator('.file-row')).toHaveCount(2);
}
const row = (page: Page, n: string) => page.locator('#file-list .file-row', { hasText: n });
test('A confirm: closing a dirty tab must wait for an answer', async ({ page }) => {
  await boot(page); await row(page, 'b.ts').click();
  await page.locator('.cm-content').click(); await page.keyboard.type('EDIT');
  await expect(page.locator('.editor-tab')).toContainText('●');
  await page.locator('.tab-close').click(); await page.waitForTimeout(200);
  await expect(page.locator('.editor-tab')).toHaveCount(1);
});
test('B confirm: Reload on a dirty tab must wait for an answer', async ({ page }) => {
  await boot(page); await row(page, 'b.ts').click();
  await page.locator('.cm-content').click(); await page.keyboard.type('EDIT');
  await action(page,'reload-file'); await page.waitForTimeout(200);
  await expect(page.locator('.cm-content')).toContainText('EDIT');
});
test('C reopening a change shows the current diff', async ({ page }) => {
  await boot(page); await page.locator('#changes-tab').click(); await row(page, 'b.ts').click();
  await expect(page.locator('.cm-content')).toContainText('diff v1');
  await page.evaluate(() => { (window as any).diff = 'diff v2\n'; });
  await row(page, 'b.ts').click(); await page.waitForTimeout(200);
  await expect(page.locator('.cm-content')).toContainText('diff v2');
});
test('D switching to a clean tab an agent edited shows the new text', async ({ page }) => {
  await boot(page); await row(page, 'b.ts').click(); await expect(page.locator('.cm-content')).toContainText('let b'); await row(page, 'a.md').click();
  await expect(page.locator('.editor-tab')).toHaveCount(2);
  await page.evaluate(() => { (window as any).disk['b.ts'] = 'agent wrote this\n'; });
  await page.locator('.editor-tab button', { hasText: 'b.ts' }).first().click(); await page.waitForTimeout(200);
  await expect(page.locator('.cm-content')).toContainText('agent wrote this');
});
test('E close guard: cancel keeps, save all saves then destroys', async ({ page }) => {
  await boot(page); await row(page, 'b.ts').click();
  await page.locator('.cm-content').click(); await page.keyboard.type('EDIT');
  const close = () => page.evaluate(() => { const w = window as any; w.__TAURI_INTERNALS__.callbacks.get(w.closeId)({ event: 'tauri://close-requested', id: 1, payload: null }); });
  await close(); await page.locator('#close-cancel').click(); await page.waitForTimeout(100);
  expect(await page.evaluate(() => (window as any).destroyed)).toBeUndefined();
  await close(); await page.keyboard.press('Escape'); await page.waitForTimeout(100);
  expect(await page.evaluate(() => (window as any).destroyed)).toBeUndefined();
  await close(); await page.locator('#close-save').click();
  await expect.poll(() => page.evaluate(() => (window as any).destroyed)).toBe(true);
  expect(await page.evaluate(() => (window as any).disk['b.ts'])).toContain('EDIT');
});
test('F preview renders under the shipped CSP, runs no script', async ({ page }) => {
  const seen: string[] = []; const failed: string[] = []; page.on('request', r => seen.push(r.url())); page.on('requestfailed', r => failed.push(r.url() + ' ' + r.failure()?.errorText)); let reached = 0; await page.context().route('https://evil.example/**', r => { reached++; return r.fulfill({ body: '' }); });
  await page.route('**/*', async route => { if (route.request().resourceType() !== 'document' || route.request().frame() !== page.mainFrame()) return route.continue();
    const r = await route.fetch(); await route.fulfill({ response: r, headers: { ...r.headers(), 'content-security-policy': conf.app.security.csp.replace("connect-src", "connect-src 'self' ws:") } }); });
  await boot(page);
  await page.evaluate(() => { (window as any).disk['a.md'] = '# Title\n\n<script>top.pwn=1</script><img src="https://evil.example/x.png" onerror="top.pwn=1">\n\n[l](https://evil.example)\n'; });
  await row(page, 'a.md').click(); await page.locator('#preview-file').click();
  await expect(page.frameLocator('#preview-frame').locator('h1')).toHaveText('Title', { timeout: 4000 });
  await expect(page.frameLocator('#preview-frame').locator('h1')).toHaveCSS('font-family', /system-ui/);
  expect(await page.evaluate(() => (window as any).pwn)).toBeUndefined();
  await page.waitForTimeout(300); console.log('RESULT', JSON.stringify({ reached, failed })); expect(reached).toBe(0);
});
test('G a kept-backup warning is still visible after the window regains focus', async ({ page }) => {
  await boot(page); await row(page, 'b.ts').click(); await page.locator('.cm-content').click(); await page.keyboard.type('E');
  await page.evaluate(() => { (window as any).warn = 'Its version was kept as X.bak'; });
  await page.keyboard.press('Control+s'); await expect(page.locator('#notice')).toContainText('X.bak');
  await row(page, 'a.md').click(); await page.waitForTimeout(200);
  await expect(page.locator('body')).toContainText('X.bak');
});
test('H look', async ({ page }) => {
  await boot(page); await page.evaluate(() => { (window as any).disk['b.ts'] = "import { a } from './a';\n// note\nexport const hello = (name: string) => `hi ${name}`;\nclass A { n = 1; ok = true; }\n"; });
  await row(page, 'b.ts').click(); await page.waitForTimeout(400); await page.screenshot({ path: process.env.SHOT });
});
