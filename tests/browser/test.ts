import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { test as base } from '@playwright/test'
import { healthy } from '../support/go-server.js'

export { expect } from '@playwright/test'
export type { APIRequestContext, Locator, Page } from '@playwright/test'

const BASE_PORT = Number(process.env.MILO_BROWSER_BASE_PORT ?? 4312)

/**
 * Every test gets its own fixture server (the Go application over a store of its own, with provider and model
 * substitutes; see server/internal/api/browserfixture) on its worker's port, so tests running in parallel never
 * share provider substitutes, held phases or runner capacity, and the server's control pass covers only the
 * test's own projects. `baseURL` points the test at its server.
 */
export const test = base.extend<{ server: string }>({
  server: [
    // eslint-disable-next-line no-empty-pattern
    async ({}, use, testInfo) => {
      const port = BASE_PORT + testInfo.parallelIndex
      const server = spawn(process.env.MILO_BROWSER_FIXTURE!, ['-port', String(port)], {
        env: process.env,
        stdio: ['ignore', 'ignore', 'inherit'],
      })
      const url = `http://127.0.0.1:${port}`
      try {
        await healthy(url, server, 60_000)
        await use(url)
      } finally {
        if (server.exitCode === null) {
          server.kill('SIGTERM')
          await once(server, 'exit')
        }
      }
    },
    { timeout: 90_000 },
  ],
  baseURL: async ({ server }, use) => use(server),
})
