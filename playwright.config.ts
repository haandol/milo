import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: './tests/browser',
  // Builds the Go fixture server once; each test runs its own on its worker's port (tests/browser/test.ts), so
  // spec files run in parallel.
  globalSetup: './tests/browser/global-setup.ts',
  fullyParallel: false,
  workers: Number(process.env.MILO_BROWSER_WORKERS ?? 3),
  timeout: 60000,
  expect: { timeout: 10000 },
  use: {
    headless: true,
    // The console follows the browser's language; the specs read its Korean texts.
    locale: 'ko-KR',
    viewport: { width: 1440, height: 1000 },
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  reporter: [['list']],
  projects: [{ name: 'milo-contributor-console', use: { browserName: 'chromium' } }],
})
