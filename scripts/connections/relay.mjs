// The other half of the forwarding functions (./functions.mjs): it takes each event from the function's queue,
// runs Milo's Go executable with it, and sends the answer back. Each executable runs under the Lambda runtime
// interface emulator in a container that shares the emulator's network, with the environment the function sent:
// the values the stacks set and the credentials of its role.
import { join } from 'node:path'
import { command, pause } from '../cloud/deploy/shell.mjs'
import { QUEUES } from './functions.mjs'
import { containerLogs } from './emulator.mjs'

const IMAGE = 'milo-connections-lambda:local'
/** What an executable reads of the function's environment; the rest describes the emulator's own runtime. */
const PASSED =
  /^(?:MILO_.+|TZ|AWS_(?:ACCESS_KEY_ID|SECRET_ACCESS_KEY|SESSION_TOKEN|REGION|DEFAULT_REGION|EXECUTION_ENV)|AWS_LAMBDA_FUNCTION_(?:NAME|VERSION|MEMORY_SIZE))$/

/** The Lambda OS-only base with git the control image is built on, which carries the interface emulator. */
export const buildLambdaImage = () =>
  command('docker', [
    'build',
    '-q',
    '--platform',
    'linux/arm64',
    '--target',
    'git',
    '-t',
    IMAGE,
    '-f',
    'server/Control.Dockerfile',
    'config',
  ])

/** The two queues of each function, which any role of the emulator's account may use. */
export async function createQueues(aws, account, names) {
  await Promise.all(
    names.flatMap((name) =>
      ['requests', 'replies'].map((kind) =>
        aws(
          'sqs',
          'create-queue',
          '--queue-name',
          `${QUEUES}-${name}-${kind}`,
          '--attributes',
          JSON.stringify({
            Policy: JSON.stringify({
              Version: '2012-10-17',
              Statement: [
                {
                  Effect: 'Allow',
                  Principal: '*',
                  Action: 'sqs:*',
                  Resource: '*',
                  Condition: { StringEquals: { 'aws:PrincipalAccount': account } },
                },
              ],
            }),
          })
        )
      )
    )
  )
}

/**
 * Relay the events of `functions` (name and executable) until `stop`. `exchanges` lists every event a function
 * received with what Milo's code answered.
 */
export function startRelay({ aws, emulator, executables, functions }) {
  const exchanges = []
  const started = new Map()
  let running = true

  /** Start a function's executable with the environment its first event came with. */
  const start = async ({ name, command: executable }, index, environment) => {
    const container = `${emulator.name}-${name}`
    // Inside the emulator's network: nothing is published.
    const [address, api] = [`127.0.0.1:${9100 + index}`, `127.0.0.1:${9200 + index}`]
    const passed = Object.keys(environment).filter((key) => PASSED.test(key))
    // The values reach docker through its own environment, never its arguments.
    await command(
      'docker',
      [
        'run',
        '--detach',
        '--name',
        container,
        '--platform',
        'linux/arm64',
        '--network',
        `container:${emulator.name}`,
        '--cap-drop=ALL',
        '--security-opt=no-new-privileges',
        ...passed.flatMap((key) => ['--env', key]),
        '--env',
        `AWS_ENDPOINT_URL=${emulator.endpoint}`,
        '--env',
        'AWS_CA_BUNDLE=/emulator/ca.pem',
        // The deployment steps answer CloudFormation at an address of the emulator, without the AWS SDK.
        '--env',
        'SSL_CERT_FILE=/emulator/ca.pem',
        '--env',
        'AWS_DISABLE_HOST_PREFIX_INJECTION=true',
        '--env',
        'AWS_LAMBDA_FUNCTION_TIMEOUT=300',
        '--volume',
        `${join(emulator.files, 'ca.pem')}:/emulator/ca.pem:ro`,
        '--volume',
        `${executables}:/opt/milo/bin:ro`,
        '--entrypoint',
        '/usr/local/bin/aws-lambda-rie',
        IMAGE,
        '--runtime-interface-emulator-address',
        address,
        '--runtime-api-address',
        api,
        `/opt/milo/bin/${executable}`,
      ],
      { env: Object.fromEntries(passed.map((key) => [key, environment[key]])) }
    )
    return { container, address, environment }
  }

  const answer = async (name, event) => {
    const { container, address } = started.get(name)
    const body = await command(
      'docker',
      [
        'exec',
        '--interactive',
        container,
        'curl',
        '--silent',
        '--show-error',
        '--fail',
        '--retry',
        '5',
        '--retry-connrefused',
        '--data-binary',
        '@-',
        `http://${address}/2015-03-31/functions/function/invocations`,
      ],
      { input: JSON.stringify(event), encoding: 'latin1' }
    )
    let parsed = null
    try {
      parsed = JSON.parse(body)
    } catch {
      // The API's answer is a stream: its status and headers, eight zero bytes and the body.
    }
    return { body, failed: Boolean(parsed?.errorType), parsed }
  }

  const serve = async (one, index) => {
    const { name } = one
    const url = async (kind) =>
      (await aws('sqs', 'get-queue-url', '--queue-name', `${QUEUES}-${name}-${kind}`)).QueueUrl
    const [requests, replies] = await Promise.all([url('requests'), url('replies')])
    while (running) {
      const found = await aws('sqs', 'receive-message', '--queue-url', requests, '--wait-time-seconds', '2')
      for (const message of found?.Messages ?? []) {
        const { id, event, environment } = JSON.parse(message.Body)
        await aws('sqs', 'delete-message', '--queue-url', requests, '--receipt-handle', message.ReceiptHandle)
        if (!started.has(name)) started.set(name, await start(one, index, environment))
        const { body, failed, parsed } = await answer(name, event).catch((error) => ({
          body: JSON.stringify({ errorType: 'RelayFailure', errorMessage: error.message }),
          failed: true,
          parsed: { errorType: 'RelayFailure', errorMessage: error.message },
        }))
        exchanges.push({ name, event, failed, answer: parsed })
        const reply = { id, failed, body: Buffer.from(body, 'latin1').toString('base64') }
        await aws('sqs', 'send-message', '--queue-url', replies, '--message-body', JSON.stringify(reply))
      }
    }
  }
  // A relay that stops while it is needed shows as the connections that never answer; its own error names why.
  let failure
  const loops = functions.map((one, index) =>
    serve(one, index).catch((error) => {
      failure ??= error
    })
  )

  const until = async (read, seconds) => {
    const deadline = Date.now() + seconds * 1000
    for (;;) {
      if (failure) throw failure
      const found = read()
      if (found) return found
      if (Date.now() > deadline) return null
      await pause(250)
    }
  }
  return {
    exchanges,
    /** The first exchange of `name` that `match` accepts, waiting for it up to `seconds`. */
    exchange: (name, match, seconds) =>
      until(() => exchanges.find((one) => one.name === name && match(one.event)), seconds),
    /** The environment of `name`, its role's credentials included, once its first event came. */
    environment: (name, seconds) => until(() => started.get(name)?.environment, seconds),
    logs: (name) => containerLogs(started.get(name).container),
    /** End the relay before the emulator goes away, so that no call of it is left waiting. */
    stop: async () => {
      running = false
      await Promise.all(loops)
      const containers = [...started.values()].map((one) => one.container)
      if (containers.length) await command('docker', ['rm', '--force', ...containers]).catch(() => {})
    },
  }
}
