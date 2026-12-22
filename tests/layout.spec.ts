import { test, expect, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';

// Tests src/layout.ts by itself with real pointer and keyboard input. Every request is answered here,
// so it needs neither a build nor the preview server. Integration belongs in workbench.spec.ts.
const KEY = 'lean-ide.layout.v1';
const HANDLE = 5;
const script = stripTypeScriptTypes(readFileSync(new URL('../src/layout.ts', import.meta.url), 'utf8'));
const html = `<!doctype html><style>
  body{margin:0}[hidden]{display:none!important}
  #layout{display:flex;height:100vh}#sidebar{overflow:hidden}
  #sidebar-resize{width:${HANDLE}px;flex-shrink:0}#terminal-resize{height:${HANDLE}px;flex-shrink:0}
  .workbench{flex:1;min-width:0;display:flex;flex-direction:column}#editor{flex:1;min-height:0}
  </style><div id="layout"><aside id="sidebar"></aside><div id="sidebar-resize"></div>
  <section class="workbench"><div id="editor"></div><div id="terminal-resize"></div>
  <section id="terminal-panel"></section></section></div>
  <script type="module">
    import { initLayout } from '/layout.js';
    const $ = id => document.getElementById(id);
    window.live = 0; window.ended = 0;
    window.layout = initLayout({ container: $('layout'), sidebar: $('sidebar'), sidebarHandle: $('sidebar-resize'),
      terminal: $('terminal-panel'), terminalHandle: $('terminal-resize'),
      onResize: () => window.live++, onResizeEnd: () => window.ended++ });
  </script>`;

async function open(page: Page, stored?: string) {
  await page.route('http://layout.test/**', route => route.request().url().endsWith('/layout.js')
    ? route.fulfill({ contentType: 'text/javascript', body: script })
    : route.fulfill({ contentType: 'text/html', body: html }));
  if (stored !== undefined) await page.addInitScript(([key, value]) => {
    if (!sessionStorage.getItem('seeded')) { localStorage.setItem(key, value); sessionStorage.setItem('seeded', '1'); }
  }, [KEY, stored]);
  await page.goto('http://layout.test/');
  await page.waitForFunction(() => 'layout' in window);
}
const sizes = (page: Page) => page.evaluate(() => ({
  sidebar: document.getElementById('sidebar')!.offsetWidth, terminal: document.getElementById('terminal-panel')!.offsetHeight,
  editorWidth: document.getElementById('editor')!.offsetWidth, editorHeight: document.getElementById('editor')!.offsetHeight,
}));
const counts = (page: Page) => page.evaluate(() => ({ live: (window as any).live, ended: (window as any).ended }));
async function grab(page: Page, id: string) {
  const box = (await page.locator(`#${id}`).boundingBox())!;
  const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  await page.mouse.move(point.x, point.y); await page.mouse.down();
  return point;
}

test('dragging resizes both panels, reports the end once and survives a reload', async ({ page }) => {
  await open(page);
  expect(await sizes(page)).toMatchObject({ sidebar: 240, terminal: 260 });
  let at = await grab(page, 'sidebar-resize');
  await page.mouse.move(at.x + 80, at.y, { steps: 4 }); await page.mouse.up();
  expect((await sizes(page)).sidebar).toBe(320);
  expect((await counts(page)).ended).toBe(1);
  at = await grab(page, 'terminal-resize');
  await page.mouse.move(at.x, at.y - 60, { steps: 4 }); await page.mouse.up();
  expect((await sizes(page)).terminal).toBe(320);
  expect((await counts(page)).ended).toBe(2);
  expect((await counts(page)).live).toBeGreaterThan(2);
  await page.mouse.move(at.x, at.y - 200);
  expect((await sizes(page)).terminal).toBe(320);
  await page.reload(); await page.waitForFunction(() => 'layout' in window);
  expect(await sizes(page)).toMatchObject({ sidebar: 320, terminal: 320 });
});

test('drags stop at the limits and Escape restores the earlier size', async ({ page }) => {
  await open(page);
  let at = await grab(page, 'sidebar-resize');
  await page.mouse.move(1379, at.y); expect((await sizes(page)).editorWidth).toBe(360);
  await page.mouse.move(0, at.y); expect((await sizes(page)).sidebar).toBe(160);
  await page.keyboard.press('Escape');
  expect((await sizes(page)).sidebar).toBe(240);
  await page.mouse.move(700, at.y); await page.mouse.up();
  expect((await sizes(page)).sidebar).toBe(240);
  at = await grab(page, 'terminal-resize');
  await page.mouse.move(at.x, 0); expect((await sizes(page)).editorHeight).toBe(160);
  await page.mouse.move(at.x, 879); await page.mouse.up();
  expect((await sizes(page)).terminal).toBe(100);
});

test('keyboard and double-click resize, with accurate accessible values', async ({ page }) => {
  await open(page);
  const side = page.getByRole('separator', { name: 'Resize sidebar' });
  const bottom = page.getByRole('separator', { name: 'Resize terminal' });
  await side.press('ArrowRight'); expect((await sizes(page)).sidebar).toBe(256);
  await side.press('Shift+ArrowLeft'); expect((await sizes(page)).sidebar).toBe(192);
  await side.press('Home'); expect((await sizes(page)).sidebar).toBe(160);
  await side.press('End'); expect((await sizes(page)).editorWidth).toBe(360);
  await expect(side).toHaveAttribute('aria-valuenow', String((await sizes(page)).sidebar));
  await expect(side).toHaveAttribute('aria-controls', 'sidebar');
  await side.press('ArrowUp'); await side.press('Control+ArrowLeft');
  expect((await sizes(page)).editorWidth).toBe(360);
  await side.dblclick(); expect((await sizes(page)).sidebar).toBe(240);
  await bottom.press('ArrowUp'); expect((await sizes(page)).terminal).toBe(276);
  await bottom.press('ArrowDown'); await bottom.press('ArrowDown'); expect((await sizes(page)).terminal).toBe(244);
});

test('toggles hide the panel and its handle, honour force and persist', async ({ page }) => {
  await open(page);
  const call = (name: string, force?: boolean) => page.evaluate(([n, f]) => (window as any).layout[n as string](f), [name, force] as const);
  expect(await call('toggleSidebar')).toBe(false);
  await expect(page.locator('#sidebar')).toBeHidden(); await expect(page.locator('#sidebar-resize')).toBeHidden();
  expect((await sizes(page)).editorWidth).toBe(1380);
  const before = await counts(page);
  expect(await call('toggleSidebar', false)).toBe(false); expect(await counts(page)).toEqual(before);
  expect(await call('toggleTerminal', false)).toBe(false);
  await page.reload(); await page.waitForFunction(() => 'layout' in window);
  await expect(page.locator('#sidebar')).toBeHidden(); await expect(page.locator('#terminal-panel')).toBeHidden();
  expect(await call('toggleSidebar', true)).toBe(true); expect(await call('toggleTerminal')).toBe(true);
  expect(await sizes(page)).toMatchObject({ sidebar: 240, terminal: 260 });
});

test('a small window clamps the panels without forgetting the chosen sizes', async ({ page }) => {
  await open(page, JSON.stringify({ sidebar: 700, terminal: 600 }));
  expect(await sizes(page)).toMatchObject({ sidebar: 700, terminal: 600 });
  await page.setViewportSize({ width: 900, height: 640 });
  await expect.poll(() => sizes(page)).toMatchObject({ editorWidth: 360, editorHeight: 160 });
  await expect.poll(async () => (await counts(page)).ended).toBeGreaterThan(0);
  await page.setViewportSize({ width: 300, height: 180 });
  await expect.poll(async () => (await sizes(page)).sidebar).toBe(147);
  await expect.poll(async () => (await sizes(page)).terminal).toBe(87);
  await page.setViewportSize({ width: 1380, height: 880 });
  await expect.poll(() => sizes(page)).toMatchObject({ sidebar: 700, terminal: 600 });
});

for (const [name, stored] of [
  ['invalid JSON', '{'], ['null', 'null'], ['an array', '[1,2]'],
  ['wrong types', '{"sidebar":"900","terminal":null,"sidebarVisible":"no","terminalVisible":0}'],
  ['impossible numbers', '{"sidebar":-5,"terminal":1e999}'],
]) test(`stored layout that is ${name} falls back to the defaults`, async ({ page }) => {
  await open(page, stored);
  expect(await sizes(page)).toMatchObject({ sidebar: 240, terminal: 260 });
  await expect(page.locator('#sidebar')).toBeVisible();
});

test('dispose ends a drag and removes every listener', async ({ page }) => {
  await open(page);
  const at = await grab(page, 'sidebar-resize');
  await page.mouse.move(at.x + 50, at.y);
  await page.evaluate(() => (window as any).layout.dispose());
  await page.mouse.move(at.x + 200, at.y); await page.mouse.up();
  await page.locator('#sidebar-resize').press('ArrowRight');
  expect((await sizes(page)).sidebar).toBe(240);
  expect(await page.evaluate(() => document.body.style.cursor + document.body.style.userSelect)).toBe('');
});


test('automatic grid expansion preserves the saved terminal height', async ({ page }) => {
  await open(page, JSON.stringify({ sidebar: 240, terminal: 320, sidebarVisible: true, terminalVisible: true }));
  await page.evaluate(() => (window as any).layout.makeGridRoom());
  expect((await sizes(page)).terminal).toBeGreaterThan(320);
  await page.getByRole('separator', { name: 'Resize sidebar' }).press('ArrowRight');
  expect(await page.evaluate(key => JSON.parse(localStorage.getItem(key)!).terminal, KEY)).toBe(320);
  await page.reload(); await page.waitForFunction(() => 'layout' in window);
  expect((await sizes(page)).terminal).toBe(320);
});


test('Escape restores the expanded grid height after a cancelled drag', async ({ page }) => {
  await open(page);await page.evaluate(() => (window as any).layout.makeGridRoom());
  const height=(await sizes(page)).terminal;
  const at=await grab(page,'terminal-resize');await page.mouse.move(at.x,at.y+50);
  await page.keyboard.press('Escape');await page.mouse.up();
  expect((await sizes(page)).terminal).toBe(height);
});
