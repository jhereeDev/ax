import { test, expect, type Page } from '@playwright/test';
import { spawn, type ChildProcess } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'vite';

// Bundles src/language.ts alone and serves it from here, so no app build or preview server is needed.
// The first group talks to the real TypeScript server from node_modules; only the Rust transport is
// replaced, by a small Node bridge. The second group scripts a server to reach failure paths.
const project = fileURLToPath(new URL('..', import.meta.url)).replaceAll('\\','/');
let bundle = '';
test.beforeAll(async () => {
  const entry = `
    import { createLanguage } from '${project}src/language.ts';
    import { EditorView } from '@codemirror/view'; import { EditorState, Text } from '@codemirror/state';
    Object.assign(window, { createLanguage, sync(files) { window.language.syncDocuments(files.map(([path, text]) => ({ path, doc: Text.of(text.split('\\n')) }))); }, show(text, extension) {
      const state = EditorState.create({ doc: text, extensions: extension });
      if (window.view) window.view.setState(state); else window.view = new EditorView({ parent: document.body, state });
    } });`;
  const result = await build({ root: project, configFile: false, logLevel: 'error', build: { write: false, minify: false, rollupOptions: { input: 'virtual:entry', output: { format: 'es' } } },
    plugins: [{ name: 'entry', resolveId: id => id === 'virtual:entry' ? `${project}virtual-entry.js` : null, load: id => id.endsWith('virtual-entry.js') ? entry : null }] }) as any;
  bundle = (Array.isArray(result) ? result[0] : result).output.find((chunk: any) => chunk.isEntry).code;
});

type Server = { receive(message: any, reply: (message: object) => void): void; stop?(): void };
const calls: string[] = [];
async function open(page: Page, server: Server, root: string) {
  calls.length = 0;
  let order = Promise.resolve();
  const reply = (message: object) => { order = order.then(() => page.evaluate(m => (window as any).output?.onmessage(m), JSON.stringify({ jsonrpc: '2.0', ...message }))).catch(() => {}); };
  await page.exposeFunction('bridge', (command: string, data?: string) => {
    calls.push(command);
    if (command === 'language_write') server.receive(JSON.parse(data!), reply);
    if (command === 'stop_language') server.stop?.();
  });
  await page.route('http://language.test/**', route => route.request().url().endsWith('.js')
    ? route.fulfill({ contentType: 'text/javascript', body: bundle }) : route.fulfill({ contentType: 'text/html', body: '<!doctype html><body><script type="module" src="/app.js"></script>' }));
  await page.addInitScript(() => {
    const w = window as any; w.notices = []; w.opened = []; let next = 0;
    w.__TAURI_INTERNALS__ = { transformCallback: () => ++next, unregisterCallback() {}, invoke: async (command: string, args: any) => {
      if (command === 'start_language') { if (w.startError) throw w.startError; w.output = args.output; }
      await w.bridge(command, args?.data);
    } };
  });
  await page.goto('http://language.test/'); await page.waitForFunction(() => 'createLanguage' in window);
  return page.evaluate(async folder => {
    const w = window as any;
    try { w.language = await w.createLanguage(folder, (s: string) => w.notices.push(s), (path: string, line: number) => w.opened.push([path, line])); return ''; }
    catch (e) { return String(e); }
  }, root);
}
const show = (page: Page, path: string, text: string) => page.evaluate(([p, t]) => { const w = window as any; w.show(t, w.language.extension(p)); }, [path, text]);
const select = (page: Page, position: number) => page.evaluate(p => { const v = (window as any).view; v.focus(); v.dispatch({ selection: { anchor: p } }); }, position);
const state = (page: Page, name: string) => page.evaluate(n => (window as any)[n], name);

test.describe('real TypeScript server', () => {
  let folder: string, child: ChildProcess;
  test.beforeEach(() => {
    folder = realpathSync(mkdtempSync(join(tmpdir(), 'lean language ')));
    writeFileSync(join(folder, 'tsconfig.json'), '{"compilerOptions":{"strict":true,"module":"esnext","moduleResolution":"bundler"}}');
    writeFileSync(join(folder, 'other file.ts'), '\n/** Says <img src=x onerror=alert(1)> [link](https://evil.example). */\nexport const hello = (name: string) => name;\n');
  });
  test.afterEach(() => { child?.kill(); rmSync(folder, { recursive: true, force: true }); });
  const text = 'import { hello } from "./other file";\nconst count: number = hello("a");\nhello("b");\n';

  async function start(page: Page) {
    child = spawn(process.execPath, [join(project, 'node_modules/typescript/bin/tsc'), '--lsp', '--stdio'], { stdio: ['pipe', 'pipe', 'ignore'] });
    const server = child;
    // The page may still send a delayed message while a finished test is being cleaned up.
    server.stdin!.on('error', error => { if (!server.killed) throw error; });
    let buffer = Buffer.alloc(0), deliver: (message: object) => void = () => {};
    child.stdout!.on('data', data => {
      buffer = Buffer.concat([buffer, data]);
      for (;;) {
        const end = buffer.indexOf('\r\n\r\n'); if (end < 0) return;
        const length = Number(/content-length: (\d+)/i.exec(buffer.subarray(0, end).toString())![1]);
        if (buffer.length < end + 4 + length) return;
        deliver(JSON.parse(buffer.subarray(end + 4, end + 4 + length).toString())); buffer = buffer.subarray(end + 4 + length);
      }
    });
    const error = await open(page, { receive(message, reply) {
      deliver = reply; if (server.killed) return; const body = Buffer.from(JSON.stringify(message));
      child.stdin!.write(`Content-Length: ${body.length}\r\n\r\n`); child.stdin!.write(body);
    }, stop: () => void child.kill() }, folder);
    expect(error).toBe('');
  }

  test('shows errors, clears them after a fix and offers completions', async ({ page }) => {
    await start(page); await show(page, 'main.ts', text);
    await expect(page.locator('.cm-lintRange-error')).toHaveText('count');
    await page.evaluate(() => { const v = (window as any).view; const at = v.state.doc.toString().indexOf('number'); v.dispatch({ changes: { from: at, to: at + 6, insert: 'string' } }); });
    await expect(page.locator('.cm-lintRange-error')).toHaveCount(0);
    await select(page, text.length); await page.keyboard.type('hel');
    await expect(page.locator('.cm-tooltip-autocomplete')).toContainText('hello');
  });

  test('files changed, deleted or created on disk update the errors shown', async ({ page }) => {
    await start(page); await show(page, 'main.ts', text);
    await expect(page.locator('.cm-lintRange-error')).toHaveText('count');
    const other = join(folder, 'other file.ts');
    const changed = () => page.evaluate(() => (window as any).language.filesChanged(['other file.ts']));
    writeFileSync(other, 'export const hello = (name: string) => name.length;\n'); await changed();
    await expect(page.locator('.cm-lintRange-error')).toHaveCount(0);
    rmSync(other); await changed();
    await expect(page.locator('.cm-lintRange-error')).toHaveText('"./other file"');
    writeFileSync(other, 'export const hello = (name: string) => name.length;\n'); await changed();
    await expect(page.locator('.cm-lintRange-error')).toHaveCount(0);
  });

  test('a moved folder updates the errors shown', async ({ page }) => {
    mkdirSync(join(folder, 'lib/sub'), { recursive: true }); writeFileSync(join(folder, 'lib/sub/deep.ts'), 'export const deep = 1;\n');
    await start(page); await show(page, 'main.ts', 'import { deep } from "./lib/sub/deep";\nexport const x: string = deep;\n');
    const error = page.locator('.cm-lintRange-error');
    await expect(error).toHaveText('x');
    const move = async (from: string, to: string) => { renameSync(join(folder, from), join(folder, to)); await page.evaluate(paths => (window as any).language.filesChanged(paths), ['.', from, to]); };
    await move('lib', 'moved'); await expect(error).toHaveText('"./lib/sub/deep"');
    await move('moved', 'lib'); await expect(error).toHaveText('x');
  });

  test('unsaved text in another tab is used until it is saved or discarded', async ({ page }) => {
    await start(page); await show(page, 'main.ts', text);
    const error = page.locator('.cm-lintRange-error');
    await expect(error).toHaveText('count');
    const sync = (documents: string[][]) => page.evaluate(d => (window as any).sync(d), documents);
    const unsaved = 'export const hello = (name: string) => name.length;\n';
    await sync([['other file.ts', unsaved]]); await expect(error).toHaveCount(0);
    await sync([['other file.ts', unsaved.replace('hello', 'renamed')]]); await expect(error).toHaveText('hello');
    await sync([]); await expect(error).toHaveText('count');
    // The same through real tab switches, editing the other file in the editor.
    await sync([['other file.ts', unsaved]]); await show(page, 'other file.ts', unsaved);
    await show(page, 'main.ts', text); await expect(error).toHaveCount(0); await page.waitForTimeout(900); await expect(error).toHaveCount(0);
  });

  test('F12 opens another file at its line, or moves within this one', async ({ page }) => {
    await start(page); await show(page, 'main.ts', text);
    await select(page, text.lastIndexOf('hello') + 1); await page.keyboard.press('F12');
    await expect.poll(() => state(page, 'opened')).toEqual([['other file.ts', 3]]);
    await show(page, 'main.ts', 'const local = 1;\n\nlocal;\n');
    await select(page, 20); await page.keyboard.press('F12');
    await expect.poll(() => page.evaluate(() => (window as any).view.state.selection.main.head)).toBe(6);
    await show(page, 'main.ts', 'parseInt("1");\n'); await select(page, 2); await page.keyboard.press('F12');
    await expect.poll(async () => (await state(page, 'notices')).length + (await state(page, 'opened')).length).toBe(2);
  });

  test('hover shows documentation without links, images or scripts', async ({ page }) => {
    await start(page); await show(page, 'main.ts', text);
    await expect(page.locator('.cm-lintRange-error')).toBeVisible();
    await page.locator('.cm-line').nth(2).hover({ position: { x: 12, y: 6 } });
    const hover = page.locator('.cm-lsp-hover-tooltip');
    await expect(hover).toContainText('name: string'); await expect(hover).toContainText('Says');
    await expect(hover.locator('a, img, script, [href], [onerror]')).toHaveCount(0);
  });

  test('stopping clears errors and leaves the editor usable', async ({ page }) => {
    const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
    await start(page); await show(page, 'main.ts', text);
    await expect(page.locator('.cm-lintRange-error')).toBeVisible();
    await page.evaluate(() => Promise.all([(window as any).language.disconnect(), (window as any).language.disconnect()]));
    await expect(page.locator('.cm-lintRange-error')).toHaveCount(0);
    expect(calls.filter(c => c === 'stop_language')).toHaveLength(1);
    const before = calls.length;
    await select(page, 0); await page.keyboard.type('x'); await page.keyboard.press('F12'); await page.keyboard.press('Control+Space');
    await page.waitForTimeout(900);
    expect(calls).toHaveLength(before); expect(errors).toEqual([]); expect(await state(page, 'notices')).toEqual([]);
    expect(await page.evaluate(() => [(window as any).view.state.doc.toString()[0], (window as any).language.extension('a.ts').length])).toEqual(['x', 0]);
  });
});

test.describe('scripted server', () => {
  const scripted = (seen: any[], capabilities: object = {}): Server => ({ receive(message, reply) {
    seen.push(message); if (message.method === 'initialize') reply({ id: message.id, result: { capabilities: { textDocumentSync: 2, ...capabilities } } });
  } });
  const push = (page: Page, message: object) => page.evaluate(m => (window as any).output.onmessage(m), JSON.stringify({ jsonrpc: '2.0', ...message }));

  test('Windows folders use one URI form and accept the server\'s own spelling', async ({ page }) => {
    const seen: any[] = [];
    expect(await open(page, scripted(seen, { definitionProvider: true }), '\\\\?\\C:\\My Code\\app')).toBe('');
    expect(seen[0].params.rootUri).toBe('file:///C%3A/My%20Code/app');
    await show(page, 'src\\a.tsx', 'let a;\n');
    await expect.poll(() => seen.find(m => m.method === 'textDocument/didOpen')?.params.textDocument).toMatchObject({ uri: 'file:///C%3A/My%20Code/app/src/a.tsx', languageId: 'typescriptreact', version: 0 });
    await push(page, { method: 'textDocument/publishDiagnostics', params: { uri: 'file:///c:/My%20Code/app/src/a.tsx', version: 0, diagnostics: [{ range: { start: { line: 0, character: 4 }, end: { line: 0, character: 5 } }, message: 'bad' }] } });
    await expect(page.locator('.cm-lintRange-error')).toHaveText('a');
    const jump = async (uri: string) => {
      const count = seen.length; await select(page, 4); await page.keyboard.press('F12');
      await expect.poll(() => seen.slice(count).find(m => m.method === 'textDocument/definition')).toBeTruthy();
      await push(page, { id: seen.findLast(m => m.method === 'textDocument/definition').id, result: { uri, range: { start: { line: 6, character: 0 }, end: { line: 6, character: 1 } } } });
    };
    await jump('file:///c%3A/my%20code/app/lib/B.ts');
    await expect.poll(() => state(page, 'opened')).toEqual([['lib/B.ts', 7]]);
    await jump('file:///c%3A/My%20Code/app-other/x.ts');
    await expect.poll(() => state(page, 'notices')).toEqual(['The definition is outside this folder.']);
  });

  test('edits are sent in order and server requests are answered', async ({ page }) => {
    const seen: any[] = []; await open(page, scripted(seen), '/work');
    await show(page, 'a.ts', ''); await select(page, 0); await page.keyboard.type('abc');
    await expect.poll(() => seen.filter(m => m.method === 'textDocument/didChange').at(-1)?.params.textDocument.version).toBe(1);
    await push(page, { id: 'r1', method: 'workspace/configuration', params: { items: [{}, {}] } });
    await push(page, { id: 'r2', method: 'workspace/applyEdit', params: {} });
    await expect.poll(() => seen.find(m => m.id === 'r1')?.result).toEqual([null, null]);
    await expect.poll(() => seen.find(m => m.id === 'r2')?.result.applied).toBe(false);
    await show(page, 'b.ts', 'x');
    await expect.poll(() => seen.slice(-2).map(m => m.method)).toEqual(['textDocument/didClose', 'textDocument/didOpen']);
    expect(await page.evaluate(() => ['a.py', 'README', 'a.json'].map(p => (window as any).language.extension(p).length))).toEqual([0, 0, 0]);
  });

  test('each file is open once, with rising versions, across tabs and unsaved buffers', async ({ page }) => {
    const seen: any[] = []; await open(page, scripted(seen), '/work');
    const sync = (documents: string[][]) => page.evaluate(d => (window as any).sync(d), documents);
    const log = () => seen.filter(m => m.method.startsWith('textDocument/')).map(m => {
      const d = m.params.textDocument; return [m.method.slice(13), d.uri.slice(-4), d.version ?? '', m.params.contentChanges?.[0].text ?? d.text ?? ''].join(' ').trim();
    });
    await show(page, 'a.ts', 'a1');
    await sync([['a.ts', 'a1'], ['b.ts', 'b1'], ['notes.md', 'x']]);
    await sync([['a.ts', 'a1'], ['b.ts', 'b1']]);          // Nothing new, nothing sent.
    await show(page, 'b.ts', 'b1');                          // Already open: adopted silently.
    await show(page, 'a.ts', 'a2');                          // a.ts went to the background and came back changed.
    await sync([['b.ts', 'b2']]); await sync([]);
    await show(page, 'c.ts', 'c1');
    await expect.poll(log).toEqual(['didOpen a.ts 0 a1', 'didOpen b.ts 0 b1', 'didChange a.ts 1 a2', 'didChange b.ts 1 b2', 'didClose b.ts', 'didClose a.ts', 'didOpen c.ts 0 c1']);
  });

  test('a crash is reported once and stops the backend session', async ({ page }) => {
    await open(page, scripted([]), '/work'); await show(page, 'a.ts', 'x');
    await push(page, { method: '$/leanIde/exited', params: {} }); await push(page, { method: '$/leanIde/exited', params: {} });
    await expect.poll(() => state(page, 'notices')).toEqual(['The language server stopped unexpectedly. Language support is off.']);
    await expect.poll(() => calls.filter(c => c === 'stop_language').length).toBe(1);
  });

  test('failed starts say why and leave nothing running', async ({ page }) => {
    let silent = false;
    const refuses: Server = { receive: (message, reply) => { if (!silent) reply({ id: message.id, error: { code: 1, message: 'No TypeScript found' } }); } };
    expect(await open(page, refuses, '/work')).toContain('could not start: No TypeScript found');
    expect(calls.at(-1)).toBe('stop_language');
    const again = (root: string, startError = '') => page.evaluate(async ([folder, reason]) => { const w = window as any; w.startError = reason; try { await w.createLanguage(folder, () => {}, () => {}); return ''; } catch (e) { return String(e); } }, [root, startError]);
    expect(await again('/work', 'tsc was not found on PATH.')).toContain('tsc was not found on PATH.');
    expect(await again('\\\\server\\share')).toContain('local drive');
    silent = true;
    const dies = page.evaluate(() => { const w = window as any; w.startError = ''; w.output = undefined; return w.createLanguage('/work', () => {}, () => {}).catch(String); });
    await page.waitForFunction(() => (window as any).output); await push(page, { method: '$/leanIde/exited', params: {} });
    expect(await dies).toContain('stopped unexpectedly');
  });
});
