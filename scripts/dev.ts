// `bun run dev` runs the local installation: the Go API's local HTTP mode (`server/cmd/api`) on the API's address
// (`MILO_PORT`, 4310) and the Go worker (`server/cmd/worker`), which executes admitted work and the control loop's
// periodic pass as the dispatcher and conductor steps do on AWS. Both end when one of them does. It works with
// the services `bun run local:up` starts; `bun run local:app` instead runs these two as containers too, with the place
// of the user's own screen (scripts/local.ts), and the two must not run at once: both take the one controller
// lease and the runtime.
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { localEnvironment, root } from './go-command.js'

const environment = localEnvironment()
const apiPort = Number(environment.MILO_PORT ?? 4310)
const detached = process.platform !== 'win32'
const server = `${root}server`

const api = spawn('go', ['run', './cmd/api', '--listen', `127.0.0.1:${apiPort}`], {
  cwd: server,
  stdio: 'inherit',
  detached,
  env: environment,
})
const worker = spawn('go', ['run', './cmd/worker'], {
  cwd: server,
  stdio: 'inherit',
  detached,
  env: environment,
})
const children = [api, worker]
let stopped = false
const stop = () => {
  if (stopped) return
  stopped = true
  for (const child of children) {
    try {
      if (detached && child.pid) process.kill(-child.pid, 'SIGTERM')
      else child.kill('SIGTERM')
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ESRCH') throw error
    }
  }
}
process.on('SIGINT', stop)
process.on('SIGTERM', stop)
for (const child of children) child.on('error', stop)
await Promise.race(children.map((child) => once(child, 'exit')))
stop()
await Promise.allSettled(
  children
    .filter((child) => child.exitCode === null && child.signalCode === null)
    .map((child) => once(child, 'exit'))
)
