import { mkdir, writeFile, readFile } from 'node:fs/promises'
import { randomBytes } from 'node:crypto'
import { join, resolve } from 'node:path'
import { toolsCheckout } from './tools-lock.mjs'

try {
  process.loadEnvFile('.env')
} catch (error) {
  if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
}
const directory = resolve(process.env.MILO_DATA_DIR ?? '.milo')
await mkdir(directory, { recursive: true, mode: 0o700 })
async function createPrivate(path: string, contents: string): Promise<boolean> {
  try {
    await writeFile(path, contents, { flag: 'wx', mode: 0o600 })
    return true
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
    return false
  }
}
const configuredKey = process.env.MILO_ENCRYPTION_KEY?.trim()
if (configuredKey && !/^[a-f0-9]{64}$/.test(configuredKey))
  throw new Error('Existing data key is invalid; configuration was preserved.')
await createPrivate(resolve(directory, 'data-key'), (configuredKey ?? randomBytes(32).toString('hex')) + '\n')
if (configuredKey && (await readFile(resolve(directory, 'data-key'), 'utf8')).trim() !== configuredKey)
  throw new Error(
    'Existing data-key and .env differ; select the original encryption key before starting services. Neither file was changed.'
  )
await createPrivate(resolve(directory, 'runtime-token'), randomBytes(32).toString('base64url') + '\n')
await createPrivate(resolve(directory, 'admin-token'), randomBytes(32).toString('base64url') + '\n')
await createPrivate(
  resolve(directory, 'model-secret.json'),
  JSON.stringify(
    {
      apiKey: process.env.OPENAI_API_KEY ?? '',
      model: process.env.MILO_MODEL ?? '',
    },
    null,
    2
  ) + '\n'
)
await createPrivate(
  '.env',
  `MILO_ENVIRONMENT=development
MILO_PORT=4310
MILO_HOST=127.0.0.1
MILO_PUBLIC_URL=http://127.0.0.1:4310
MILO_DYNAMODB_ENDPOINT=http://127.0.0.1:8006
MILO_TABLE=milo-local
MILO_OBJECT_ENDPOINT=http://127.0.0.1:9006
MILO_ARTIFACT_BUCKET=milo-local
MILO_RUNTIME_URL=http://127.0.0.1:8086
MILO_MODEL=
MILO_MODEL_PROVIDER=
MILO_MODEL_REGION=
MILO_LOCAL_SANDBOX=
MILO_ADR_WRITER_PATH=${join(toolsCheckout(), 'plugins/adr-writer')}
MILO_ONTOLOGY_WRITER_PATH=${join(toolsCheckout(), 'plugins/ontology-writer')}
MILO_PROVIDER_ORIGINS=https://api.github.com,https://api.linear.app
`
)
process.stdout.write(
  'Existing configuration, credentials and data preserved.\n' +
    'Private files: .milo/data-key, runtime-token, admin-token, model-secret.json\n' +
    'Set the model name in .env and the model credential in model-secret.json.\n' +
    'Start local dependencies with bun run local:up (it also creates the canonical table and bucket), then bun run dev;\n' +
    'or run the whole local stack in containers with bun run local:app.\n'
)
