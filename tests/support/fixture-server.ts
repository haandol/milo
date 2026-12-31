import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:net'
import { serverBinary } from './server-binary.js'

/** A free loopback port. */
async function freePort(): Promise<number> {
  const server = createServer().listen(0, '127.0.0.1')
  await once(server, 'listening')
  const address = server.address()
  server.close()
  if (!address || typeof address === 'string') throw new Error('No free port')
  return address.port
}

/** Whether the process has ended, by itself or by a signal. */
const ended = (child: ChildProcess) => child.exitCode !== null || child.signalCode !== null

/** Waits until the fixture server `child` started at `url` answers its health check. */
async function healthy(url: string, child: ChildProcess, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    if (ended(child)) throw new Error('The fixture server exited before it was ready.')
    try {
      if ((await fetch(url + '/health')).ok) return
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) throw new Error('The fixture server did not become ready.')
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

/** A running fixture server: the API over a store of its own with provider and model substitutes. */
export interface FixtureServer {
  url: string
  /** Calls one of the fixture's /__fixture/ controls as the operator and answers its body. */
  control<T = Record<string, unknown>>(name: string, data?: unknown): Promise<T>
  close(): Promise<void>
}

/**
 * Builds the fixture server for this test file, so a test's own timeout never includes the build. It then answers its
 * usage once, since a system may check an executable for seconds the first time it runs.
 */
export function buildFixtureServer(): void {
  spawnSync(serverBinary('fixtureserver'), ['-help'], { stdio: 'ignore' })
}

/** Starts a fixture server with the environment's settings; see the command's documentation. */
export async function fixtureServer(env: Record<string, string> = {}): Promise<FixtureServer> {
  const port = await freePort()
  const server: ChildProcess = spawn(serverBinary('fixtureserver'), ['-port', String(port)], {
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
      if (!ended(server)) {
        server.kill('SIGTERM')
        await once(server, 'exit')
      }
    },
  }
}
