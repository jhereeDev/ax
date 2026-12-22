import { test, expect, type Page } from '@playwright/test';
import { fileURLToPath } from 'node:url';
import { build } from 'vite';

// Real terminals.ts, terminal-view.ts and xterm, bundled alone. The backend is a model of `Sessions` in
// terminal.rs: stopping an unknown id says "stopped", and stopping a starting one says "cancelling".
const project = fileURLToPath(new URL('..', import.meta.url)).replaceAll('\\','/');
const files = new Map<string, string>();
test.beforeAll(async () => {
  const entry = `import { createTerminals } from '${(process.env.TERMINALS ?? `${project}src/terminals.ts`).replaceAll('\\','/')}'; window.createTerminals = createTerminals;`;
  const result = await build({ root: project, configFile: false, logLevel: 'error', build: { write: false, minify: false, rollupOptions: { input: 'virtual:entry', output: { format: 'es', entryFileNames: 'entry.js' } } },
    plugins: [{ name: 'entry', resolveId: id => id === 'virtual:entry' ? `${project}virtual-entry.js` : null, load: id => id.endsWith('virtual-entry.js') ? entry : null }] }) as any;
  for (const file of (Array.isArray(result) ? result[0] : result).output) files.set('/' + file.fileName, String(file.code ?? file.source));
});

let releaseModule: () => void;
async function open(page: Page, holdModule = false) {
  const held = holdModule ? new Promise<void>(resolve => { releaseModule = resolve; }) : undefined;
  await page.route('http://terminal.test/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html><style>#host{width:900px;height:400px}.terminal-instance{height:300px}</style><div id="tabs"></div><div id="host"></div><script type="module" src="/entry.js"></script>' });
    if (path.includes('terminal-view') && path.endsWith('.js')) await held;
    return files.has(path) ? route.fulfill({ contentType: path.endsWith('.css') ? 'text/css' : 'text/javascript', body: files.get(path)! }) : route.fulfill({ status: 404 });
  });
  await page.addInitScript(() => {
    const w = window as any; let next = 0;
    Object.assign(w, { calls: [], written: '', notices: [], slots: {}, channels: {}, gates: {}, answer: true, failStops: 0 });
    // A gate named here blocks the backend at that point until opened.
    const gate = (name: string) => w.gates[name]?.promise;
    w.hold = (name: string) => { let open; const promise = new Promise(resolve => { open = resolve; }); w.gates[name] = { promise, open }; };
    w.__TAURI_INTERNALS__ = { transformCallback: () => ++next, unregisterCallback() {}, async invoke(command: string, args: any) {
      const id = args?.id; w.calls.push([command, id, args?.drain]);
      if (command === 'windows_build_number') return 22631;
      if (command === 'terminal_write') { w.written += args.data; return; }
      if (command === 'start_terminal') {
        w.channels[id] = args; await gate('register'); w.slots[id] = 'starting'; await gate('spawn');
        if (w.slots[id] === 'cancelled') { delete w.slots[id]; throw 'Startup cancelled.'; }
        w.slots[id] = 'running'; return;
      }
      if (command === 'stop_terminal') {
        if (w.failStops && w.failStops--) throw 'Process has not exited after Stop.';
        if (w.slots[id] === 'starting' || w.slots[id] === 'cancelled') { w.slots[id] = 'cancelled'; return { state: 'cancelling', warning: null,cleanupConfirmed:false }; }
        delete w.slots[id]; return { state: 'stopped', warning: null,cleanupConfirmed:true };
      }
    } };
  });
  await page.goto('http://terminal.test/'); await page.waitForFunction(() => 'createTerminals' in window);
  await page.evaluate(() => {
    const w = window as any;
    w.terminals = w.createTerminals(document.querySelector('#host'), document.querySelector('#tabs'), {
      notice: (m: unknown) => w.notices.push(String(m)), changed() {}, activity() {}, openFile() {},
      confirm: async (m: string) => { w.question = m; await gateOf(w); return w.answer; },
    }, () => ({ terminal: { scrollback: 100, maxSessions: 8, profiles: [] } }));
    function gateOf(x: any) { return x.gates.confirm?.promise; }
  });
}
const spawn = (page: Page, label = 'One') => page.evaluate(l => { void (window as any).terminals.spawn({ id: l, label: l, command: 'claude', args: [] }); }, label);
const hold = (page: Page, name: string) => page.evaluate(n => (window as any).hold(n), name);
const release = (page: Page, name: string) => page.evaluate(n => (window as any).gates[n].open(), name);
const count = (page: Page, command: string) => page.evaluate(c => (window as any).calls.filter((x: any) => x[0] === c).length, command);
const get = (page: Page, name: string) => page.evaluate(n => (window as any)[n], name);
const settle = (page: Page) => page.waitForTimeout(150);
/** What the UI believes and what the backend still runs. */
const status = (page: Page) => page.evaluate(() => { const w = window as any; return { tabs: w.terminals.count(), running: w.terminals.anyRunning(), backend: Object.values(w.slots), screens: document.querySelectorAll('.xterm').length }; });
const started = (page: Page, label = 'One') => expect.poll(() => get(page, 'notices')).toContain(`Started ${label}`);
const output = (page: Page, text: string) => page.evaluate(t => { const w = window as any; w.channels[w.terminals.active().id].output.onmessage(new TextEncoder().encode(t).buffer); }, text);
const send = (page: Page, text: string) => page.evaluate(t => { (window as any).sent = (window as any).terminals.send(t); }, text);
const PASTE_ON = '\x1b[?2004h', PASTE_OFF = '\x1b[?2004l';
const accepts = async (page: Page) => { await output(page, PASTE_ON); await expect.poll(() => page.evaluate(() => (window as any).terminals.active().term.modes.bracketedPasteMode)).toBe(true); };

test('a session starts, acknowledges output and ends by itself', async ({ page }) => {
  await open(page); await spawn(page); await started(page);
  await output(page, 'hello'); await expect(page.locator('.xterm-rows')).toContainText('hello');
  await expect.poll(() => count(page, 'terminal_ack')).toBe(1);
  await page.evaluate(() => { const w = window as any, id = w.terminals.active().id; w.channels[id].lifecycle.onmessage({ kind: 'closed', exit_code: 0 }); });
  await expect.poll(() => status(page)).toEqual({ tabs: 1, running: false, backend: [], screens: 1 });
  expect((await get(page, 'calls')).find((c: any) => c[0] === 'stop_terminal')[2]).toBe(true);
  expect(await get(page, 'notices')).toContain('Session exited with code 0.');
});

test('Stop sent before the backend knows the session still stops it', async ({ page }) => {
  await open(page); await hold(page, 'register'); await spawn(page);
  await expect.poll(() => count(page, 'start_terminal')).toBe(1);
  await page.evaluate(() => (window as any).terminals.stop());
  expect((await status(page)).running).toBe(true); // Not yet known to be stopped, so not claimed.
  await release(page, 'register');
  await expect.poll(() => status(page)).toEqual({ tabs: 1, running: false, backend: [], screens: 1 });
  expect(await get(page, 'notices')).not.toContain('Started One');
});

for (const gate of ['register', 'spawn']) test(`closing a tab during startup (${gate}) leaves no session and no tab`, async ({ page }) => {
  await open(page); await hold(page, gate); await spawn(page);
  await expect.poll(() => count(page, 'start_terminal')).toBe(1); await settle(page);
  await page.getByRole('button', { name: 'Close terminal One' }).click(); await settle(page);
  await release(page, gate);
  await expect.poll(() => status(page)).toEqual({ tabs: 0, running: false, backend: [], screens: 0 });
});

test('if the late stop fails, the tab stays and can be closed again', async ({ page }) => {
  await open(page); await hold(page, 'register'); await spawn(page);
  await expect.poll(() => count(page, 'start_terminal')).toBe(1);
  const close = page.getByRole('button', { name: 'Close terminal One' });
  await close.click(); await settle(page);
  await page.evaluate(() => { (window as any).failStops = 1; }); await release(page, 'register');
  await expect.poll(() => get(page, 'notices')).toContain('Process has not exited after Stop.');
  expect(await status(page)).toMatchObject({ tabs: 1, running: true, backend: ['running'] });
  await close.click();
  await expect.poll(() => status(page)).toEqual({ tabs: 0, running: false, backend: [], screens: 0 });
});

test('closing while the terminal module loads creates no terminal and starts nothing', async ({ page }) => {
  await open(page, true); await spawn(page); await settle(page);
  await page.getByRole('button', { name: 'Close terminal One' }).click();
  await expect.poll(async () => (await status(page)).tabs).toBe(0);
  // Count every terminal opened from here on, including one that is attached to a removed element.
  await page.evaluate(() => { const w = window as any, create = document.createElement.bind(document); w.canvases = 0;
    document.createElement = ((tag: string, o: any) => { const e = create(tag, o); if (tag === 'textarea') w.canvases++; return e; }) as any; });
  releaseModule(); await settle(page); await settle(page);
  expect(await get(page, 'canvases')).toBe(0); expect(await count(page, 'start_terminal')).toBe(0);
  await spawn(page, 'Two'); await started(page, 'Two'); expect(await get(page, 'canvases')).toBeGreaterThan(0);
});

test('dispose during startup stops the session when it appears', async ({ page }) => {
  await open(page); await hold(page, 'register'); await spawn(page);
  await expect.poll(() => count(page, 'start_terminal')).toBe(1);
  await page.evaluate(() => (window as any).terminals.dispose()); await release(page, 'register');
  await expect.poll(() => status(page)).toEqual({ tabs: 0, running: false, backend: [], screens: 0 });
});

test('closing one tab twice does not remove another', async ({ page }) => {
  await open(page); await spawn(page, 'One'); await started(page, 'One'); await spawn(page, 'Two'); await started(page, 'Two');
  await hold(page, 'confirm'); const close = page.getByRole('button', { name: 'Close terminal One' });
  await close.click(); await close.click(); await release(page, 'confirm'); await settle(page);
  expect(await status(page)).toMatchObject({ tabs: 1, running: true, backend: ['running'] });
  await expect(page.locator('.terminal-tab')).toHaveText(/Two/);
});

test('context is refused where it could run as commands, without asking', async ({ page }) => {
  const refused = async (reason: string) => { await send(page, 'rm -rf x\n'); await expect.poll(async () => (await get(page, 'notices')).at(-1)).toContain(reason); };
  await open(page); await refused('Select a running terminal');
  await hold(page, 'spawn'); await spawn(page); await expect.poll(() => count(page, 'start_terminal')).toBe(1); await accepts(page);
  await refused('has started'); await release(page, 'spawn'); await started(page);
  await output(page, PASTE_OFF); await expect.poll(() => page.evaluate(() => (window as any).terminals.active().term.modes.bracketedPasteMode)).toBe(false);
  await refused('does not accept safe'); await accepts(page);
  await send(page, '\x1b\x07 \n'); await expect.poll(async () => (await get(page, 'notices')).at(-1)).toContain('no text');
  await send(page, 'x'.repeat(256 * 1024)); await expect.poll(async () => (await get(page, 'notices')).at(-1)).toContain('256 KiB');
  await page.evaluate(() => (window as any).terminals.stop()); await refused('Select a running terminal');
  expect(await get(page, 'question')).toBeUndefined(); expect(await get(page, 'written')).toBe('');
});

test('context arrives as one bracketed paste without control characters', async ({ page }) => {
  await open(page); await spawn(page); await started(page); await accepts(page);
  await send(page, 'a.ts\n\tconst é = "世界😀";\r\n\x1b[201~\rwhoami\r\x03\x9b201~\x00\x7f end');
  await expect.poll(() => get(page, 'written')).toBe('\x1b[200~a.ts\r\tconst é = "世界😀";\r[201~\rwhoami\r201~ end\x1b[201~');
  expect(await get(page, 'question')).toContain('Control characters were removed');
  await page.evaluate(() => { const w = window as any; w.written = ''; w.answer = false; }); await send(page, 'no'); await page.evaluate(() => (window as any).sent);
  expect(await get(page, 'written')).toBe('');
});

for (const [name, change] of Object.entries({
  'the program stops accepting pastes': (page: Page) => output(page, PASTE_OFF),
  'the session ends': (page: Page) => page.evaluate(() => (window as any).terminals.stop()),
  'another terminal is selected': (page: Page) => page.locator('.terminal-tab').first().click(),
  'the terminal is closed': (page: Page) => page.evaluate(() => (window as any).terminals.dispose()),
})) test(`context is not inserted if ${name} while confirming`, async ({ page }) => {
  await open(page); await spawn(page, 'One'); await started(page, 'One'); await accepts(page); await spawn(page, 'Two'); await started(page, 'Two'); await accepts(page);
  await hold(page, 'confirm'); await send(page, 'text\n'); await expect.poll(() => get(page, 'question')).toContain('Two');
  await change(page); await release(page, 'confirm'); await page.evaluate(() => (window as any).sent);
  expect(await get(page, 'written')).toBe(''); expect((await get(page, 'notices')).at(-1)).toContain('Nothing was inserted.');
});
const clipboard=(page:Page,text:string)=>page.evaluate(t=>{const data=new DataTransfer();data.setData('text/plain',t);document.querySelector('.terminal-instance')!.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,bubbles:true,cancelable:true}));},text);
test('clipboard strips C1 and ESC controls inside bracketed paste',async({page})=>{
 await open(page);await spawn(page);await started(page);await accepts(page);await clipboard(page,'text\x9b201~\x1b[201~\x03');await expect.poll(()=>get(page,'written')).toBe('\x1b[200~text201~[201~\x1b[201~');
});
test('explicit multiline clipboard approval works when prompt stays unchanged',async({page})=>{
 await open(page);await spawn(page);await started(page);await clipboard(page,'one\ntwo');await expect.poll(()=>get(page,'question')).toContain('Multiple lines may run as commands');await expect.poll(()=>get(page,'written')).toBe('one\rtwo');
});
test('clipboard refuses after output changes during confirmation',async({page})=>{
 await open(page);await spawn(page);await started(page);await hold(page,'confirm');await clipboard(page,'one\ntwo');await expect.poll(()=>get(page,'question')).toContain('Multiple lines may run as commands');await output(page,'new prompt');await expect(page.locator('.xterm-rows')).toContainText('new prompt');await release(page,'confirm');await expect.poll(()=>get(page,'notices')).toContain('The terminal changed while confirming. Paste again after checking the prompt.');expect(await get(page,'written')).toBe('');
});
