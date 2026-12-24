import { defineConfig } from '@playwright/test';
export default defineConfig({
  testDir: './tests', fullyParallel: false, workers: process.env.CI ? 2 : 8,
  // WebGL is off so tests can read terminal text from the DOM renderer; webgl.spec.ts turns it on.
  use: { baseURL: 'http://127.0.0.1:1420', viewport: { width: 1380, height: 880 }, screenshot: 'only-on-failure', launchOptions: { args: ['--disable-3d-apis'] } },
  webServer: { command: 'npm run preview', url: 'http://127.0.0.1:1420', reuseExistingServer: false },
});
