import { spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:net'
import { goBinary, healthy } from './go-server.js'

/** A free loopback port. */
async function freePort(): Promise<number> {
  const server = createServer().listen(0, '127.0.0.1')
  await once(server, 'listening')
  const address = server.address()
  server.close()
  if (!address || typeof address === 'string') throw new Error('No free port')
  return address.port
}

/** A running Go fixture server: the API over a store of its own with provider and model substitutes. */
export interface GoFixture {
  url: string
  /** Calls one of the fixture's /__fixture/ controls as the operator and answers its body. */
  control<T = Record<string, unknown>>(name: string, data?: unknown): Promise<T>
  close(): Promise<void>
}

const FIXTURE_PACKAGE = './internal/api/browserfixture'

/** Builds the fixture server for this test process, so a test's own timeout never includes the build. */
export function buildGoFixture(): void {
  goBinary(FIXTURE_PACKAGE)
}

/** Starts a Go fixture server with the environment's settings; see the command's documentation. */
export async function goFixture(env: Record<string, string> = {}): Promise<GoFixture> {
  const port = await freePort()
  const server: ChildProcess = spawn(goBinary(FIXTURE_PACKAGE), ['-port', String(port)], {
    env: { ...process.env, ...env },
    stdio: ['ignore', 'ignore', 'inherit'],
  })
  const url = `http://127.0.0.1:${port}`
  await healthy(url, server)
  return {
    url,
    async control(name, data = {}) {
      const answer = await fetch(`${url}/__fixture/${name}`, {
        method: 'POST',
        headers: { authorization: 'Bearer test-admin-token', 'content-type': 'application/json' },
        body: JSON.stringify(data),
      })
      const body = await answer.json()
      if (!answer.ok) throw new Error(`fixture control ${name}: ${answer.status} ${JSON.stringify(body)}`)
      return body
    },
    async close() {
      if (server.exitCode === null) {
        server.kill('SIGTERM')
        await once(server, 'exit')
      }
    },
  }
}
