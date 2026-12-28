import { defineConfig } from 'vitest/config'

export default defineConfig({
  resolve: { conditions: ['development'] },
  test: {
    include: ['packages/**/*.test.ts', 'tests/**/*.test.ts', 'scripts/**/*.test.mjs'],
    // The CDK app's tests run once, in `bun run infra:verify` with the infra package's own configuration.
    exclude: ['**/node_modules/**', '**/dist/**', 'packages/infra/**'],
    testTimeout: 15000,
    hookTimeout: 30000,
    // Files run in parallel processes, one per core; each test keeps its own store, ports and temporary
    // directories. Much of a test waits on timers and I/O, so fewer processes leave cores idle.
    maxWorkers: '100%',
    restoreMocks: true,
    // Modules are imported as they are. The CommonJS help vitest gives otherwise loses exports of ES modules on Bun.
    deps: { interopDefault: false },
  },
})
