import { test, expect } from '@playwright/test';
import { readdirSync } from 'node:fs';

test('browser preview is honest and loads no terminal/editor before use', async ({ page }) => {
  const requests: string[] = []; page.on('request', r => requests.push(r.url()));
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'TX' })).toBeVisible();
  await expect(page.locator('#notice')).toContainText('Browser preview');
  await expect(page.getByRole('button', { name: 'Start session' })).toBeDisabled();
  await page.getByRole('button', { name: 'Open a workspace' }).click();
  await expect(page.locator('#notice')).toContainText('Run the Windows desktop app');
  expect(requests.some(url => /terminal-view|source-view/.test(url))).toBe(false);
  expect(errors).toEqual([]);
  await page.screenshot({ path: 'test-results/welcome.png' });
});

test('workspace, source, Git and terminal lifecycle with mocked IPC', async ({ page }) => {
  await page.addInitScript(() => {
    const w = window as any;
    w.isTauri = true;
    w.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" } },
      callbacks: new Map(), next: 0,
      transformCallback(callback: any) { const id = ++this.next; this.callbacks.set(id, callback); return id; },
      unregisterCallback(id: number) { this.callbacks.delete(id); },
      async invoke(command: string, args: any) {
        w.calls.push({ command, id: args?.id, data: args?.data });
        switch (command) {
          case 'plugin:dialog|open': return 'C:\\fixture';
          case 'open_workspace': return 'C:\\fixture';
          case 'list_directory': return { entries: [{ name: 'hello.ts', path: 'hello.ts', directory: false }], truncated: false };
          case 'plugin:event|listen': return 1;
          case 'read_document': return {path: 'hello.ts', text: 'const greeting = \"hello\";\n'};
          case 'read_file': return 'const greeting = "hello";\n';
          case 'git_changes': return [{ path: 'hello.ts', status: ' M' }];
          case 'git_diff': return 'diff --git a/hello.ts b/hello.ts\n+const greeting = "hello";\n';
          case 'windows_build_number':
            if (w.failBuildQuery) throw new Error('Could not determine the Windows build');
            if (w.holdBuildQuery) return new Promise(resolve => { w.resolveBuildQuery = () => resolve(19045); });
            return 19045;
          case 'start_terminal':
            if (w.holdStart) return new Promise((_, reject) => { w.rejectStart = reject; });
            w.outputChannel = args.output;
            w.lifecycleChannel = args.lifecycle;
            args.output.onmessage(new TextEncoder().encode('Fixture terminal ready\r\n').buffer);
            return;
          case 'stop_terminal':
            if (w.holdStart) { w.rejectStart(new Error('Startup cancelled')); await new Promise(resolve => setTimeout(resolve, 30)); return { state: 'cancelling', warning: null }; }
            return { state: 'stopped', warning: null };
          case 'terminal_ack': case 'terminal_resize': case 'terminal_write': return;
          case 'read_recovery': return {text:''};
          case 'write_recovery': case 'watch_workspace': return;
          default: throw new Error(`Unexpected command ${command}`);
        }
      },
    };
    w.calls = [];
  });
  const errors: string[] = []; page.on('pageerror', e => errors.push(e.message));
  await page.goto('/');
  await page.getByRole('button', { name: 'Open a workspace' }).click();
  await page.locator('#file-list').getByRole('treeitem', { name: 'hello.ts', exact:true }).click();
  await expect(page.locator('.cm-content')).toContainText('const greeting');
  await expect(page.locator('.cm-content')).toHaveAttribute('contenteditable', 'true');
  await page.locator('#changes-tab').click();
  await page.locator('#file-list').getByRole('button', { name: 'hello.ts', exact:true }).click();
  await expect(page.locator('#source-title')).toContainText('changes against HEAD');
  await page.evaluate(() => { (window as any).failBuildQuery = true; });
  await page.getByRole('button', { name: 'Start session' }).click();
  await expect(page.locator('#notice')).toContainText('Could not determine the Windows build');
  await expect(page.locator('#session-state')).toHaveText('Stopped');
  expect(await page.evaluate(() => (window as any).calls.some((c: any) => c.command === 'start_terminal'))).toBe(false);
  await page.evaluate(() => { (window as any).failBuildQuery = false; (window as any).holdBuildQuery = true; });
  await page.getByRole('button', { name: 'Start session' }).click();
  await expect.poll(() => page.evaluate(() => !!(window as any).resolveBuildQuery)).toBe(true);
  await page.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(page.locator('#session-state')).toHaveText('Stopped');
  await page.getByRole('button', { name: 'Start session' }).click();
  await page.evaluate(() => { (window as any).resolveBuildQuery(); });
  await expect(page.locator('.xterm')).toHaveCount(2); // Cancelled tab and new independent session.
  expect(await page.evaluate(() => (window as any).calls.filter((c: any) => c.command === 'windows_build_number').length)).toBe(2);
  await expect(page.locator('#session-state')).toHaveText('Running');
  await expect(page.locator('#open-folder')).toBeEnabled(); // Leaving asks first; see projects.spec.ts.
  await expect.poll(async () => page.evaluate(() => (window as any).calls.some((c: any) => c.command === 'terminal_ack'))).toBe(true);
  await page.evaluate(() => {
    const w = window as any;
    w.outputChannel.onmessage(new TextEncoder().encode('\x1b[').buffer);
    w.outputChannel.onmessage(new TextEncoder().encode('6n').buffer);
  });
  await expect.poll(() => page.evaluate(() => (window as any).calls.filter((c: any) =>
    c.command === 'terminal_write' && /^\x1b\[\d+;\d+R$/.test(c.data)).length)).toBe(1);
  await page.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(page.locator('#session-state')).toHaveText('Stopped');
  await expect(page.locator('#open-folder')).toBeEnabled();
  await page.getByRole('button', { name: 'Start session' }).click();
  await expect(page.locator('#session-state')).toHaveText('Running');
  await page.evaluate(() => {
    const w = window as any;
    w.outputChannel.onmessage(new TextEncoder().encode('Final diagnostic\r\n').buffer);
    w.lifecycleChannel.onmessage({ kind: 'closed', exit_code: 7 });
  });
  await expect(page.locator('#session-state')).toHaveText('Stopped');
  await expect(page.locator('#notice')).toHaveText('Session exited with code 7.');
  await expect(page.locator('.terminal-pane.active .xterm-rows')).toContainText('Final diagnostic');
  await page.evaluate(() => { (window as any).holdStart = true; });
  await page.getByRole('button', { name: 'Start session' }).click();
  await expect.poll(() => page.evaluate(() => !!(window as any).rejectStart)).toBe(true);
  await page.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(page.locator('#session-state')).toHaveText('Stopped');
  await expect(page.getByRole('button', { name: 'Start session' })).toBeEnabled();
  await page.screenshot({ path: 'test-results/workbench.png' });
  expect(errors).toEqual([]);
});

test('Stop while the terminal module loads never launches a backend session', async ({ page }) => {
  await page.addInitScript(() => {
    const w = window as any; w.isTauri = true; w.starts = 0;
    w.__TAURI_INTERNALS__ = { async invoke(cmd: string) {
      if (cmd === 'plugin:dialog|open' || cmd === 'open_workspace') return 'C:\\fixture';
      if (cmd === 'windows_build_number') return 22631;
      if (cmd === 'git_changes') return [];
      if (cmd === 'list_directory') return { entries: [], truncated: false };
      if (cmd === 'stop_terminal') return { state: 'stopped', warning: null };
      if (cmd === 'start_terminal') { w.starts++; return; }
      if(cmd==='read_recovery')return {text:''};
      if(cmd==='write_recovery'||cmd==='watch_workspace')return;
      throw new Error(`Unexpected command ${cmd}`);
    }};
  });
  let release!: () => void; let requested!: () => void;
  const hold = new Promise<void>(resolve => { release = resolve; });
  const reached = new Promise<void>(resolve => { requested = resolve; });
  await page.route('**/terminal-view-*.js', async route => { requested(); await hold; await route.continue(); });
  await page.goto('/');
  await page.getByRole('button', { name: 'Open a workspace' }).click();
  await page.getByRole('button', { name: 'Start session' }).click(); await reached;
  await page.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(page.locator('#session-state')).toHaveText('Stopped');
  release();
  await expect(page.locator('.xterm')).toBeAttached();
  expect(await page.evaluate(() => (window as any).starts)).toBe(0);
  await expect(page.getByRole('button', { name: 'Start session' })).toBeEnabled();
});

test('window remains usable at minimum desktop size', async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 640 }); await page.goto('/');
  await expect(page.getByRole('button', { name: 'Open a workspace' })).toBeInViewport();
  await expect(page.locator('#profile-menu')).toBeInViewport();
  await expect(page.locator('#stop-terminal')).toBeInViewport();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
});


test('real terminal factory supplies the native build to xterm on both sides of 21376', async ({ page }) => {
  const chunk = readdirSync('dist/assets').find(name => /^terminal-view-.*\.js$/.test(name));
  expect(chunk).toBeTruthy();
  await page.goto('/');
  const options = await page.evaluate(async (url) => {
    const { createTerminal } = await import(url);
    return [19045, 22631].map(build => {
      const host = document.createElement('div'); document.body.append(host);
      const { terminal } = createTerminal(host, () => {}, build);
      const actual = { ...terminal.options.windowsPty };
      terminal.dispose(); host.remove();
      return actual;
    });
  }, `/assets/${chunk}`);
  expect(options).toEqual([
    { backend: 'conpty', buildNumber: 19045 },
    { backend: 'conpty', buildNumber: 22631 },
  ]);
});
