import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { createRequire } from 'node:module'
import { containerArguments } from './browser-container.mjs'

try {
  process.loadEnvFile('.env')
} catch (error) {
  if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
}
if (process.env.MILO_ENVIRONMENT === 'production')
  throw new Error('Browser verification requires local test services.')
const databaseUrl = process.env.MILO_TEST_DATABASE_URL ?? 'postgres://milo:milo-local@127.0.0.1:5436/milo'
if (!['127.0.0.1', 'localhost', '[::1]'].includes(new URL(databaseUrl).hostname))
  throw new Error('Browser verification accepts a loopback test database only.')

const environment = { ...process.env, MILO_TEST_DATABASE_URL: databaseUrl }
const args = process.argv.slice(2)
// MILO_BROWSER_IMAGE runs the same checks in that image (scripts/browser-container.mjs) instead of on the host.
const image = process.env.MILO_BROWSER_IMAGE
const goSetting = (name: string) => execFileSync('go', ['env', name], { encoding: 'utf8' }).trim()
const child = image
  ? spawn(
      'docker',
      containerArguments({
        image,
        root: process.cwd(),
        node: process.execPath,
        go: { root: goSetting('GOROOT'), cache: goSetting('GOCACHE'), modules: goSetting('GOMODCACHE') },
        environment,
        user: { uid: process.getuid?.() ?? 0, gid: process.getgid?.() ?? 0 },
        command: [
          process.execPath,
          createRequire(import.meta.url).resolve('@playwright/test/cli'),
          'test',
          ...args,
        ],
      }),
      { stdio: 'inherit', env: environment }
    )
  : spawn('pnpm', ['exec', 'playwright', 'test', ...args], { stdio: 'inherit', env: environment })
const [code] = await once(child, 'exit')
process.exitCode = typeof code === 'number' ? code : 1
