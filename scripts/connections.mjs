// One command checks the connections of an installation before it is deployed:
//   pnpm test:connections [--keep]
// It starts AWS Emulator in a container of its own, installs Milo's stacks into it with the deployment command's
// own steps, uses the connections between the installed services as Milo does (./connections/checks.mjs) and
// removes it. It needs Docker and the AWS CLI, no AWS credentials, and cannot reach an AWS account. It fails and
// names the connection when one is broken, and prints what the emulator does not do as AWS does and what it
// therefore skipped. `--keep` leaves the emulator running and prints the environment that reaches it.
import { createHash } from 'node:crypto'
import { mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  CANONICAL_TABLE,
  DEFAULT_NAMESPACE,
  DEFAULT_REGION,
  stackNames,
} from '../packages/infra/src/config.ts'
import { CODE_SHA256, LAMBDA_PACKAGES } from '../packages/infra/src/lambda-packages.ts'
import { buildDevelopmentExecutables } from './cloud/build-go.mjs'
import { json, main, requireValue } from './cloud/common.mjs'
import {
  foundationParameters,
  platformParameters,
  templateDefaults,
  templateParameters,
} from './cloud/deploy/rules.mjs'
import { clients, command, pause } from './cloud/deploy/shell.mjs'
import { stacks } from './cloud/deploy/stacks.mjs'
import { releasePlan } from './cloud/release-plan.mjs'
import { CHECKS, PAGE, refusals } from './connections/checks.mjs'
import {
  SHARED_OBSERVABILITY,
  sharedObservability,
  turnOnTransactionSearch,
} from './connections/observability.mjs'
import { EMULATOR_ACCOUNT, startEmulator } from './connections/emulator.mjs'
import { buildLambdaImage, createQueues, startRelay } from './connections/relay.mjs'
import { ADJUSTMENTS, GO_FUNCTIONS, adjust } from './connections/template.mjs'

/** What this command leaves out of an installation, and why. */
export const SKIPPED = [
  [
    'image and Lambda zip builds',
    'the emulator has no ARM64 CodeBuild; pnpm cloud:build and cloud:zip build them',
  ],
  [
    'publication of the console',
    'its AWS CLI layer is an AWS-owned asset; the test uploads a page of its own',
  ],
  ['Code Runtime invocation', 'the emulator records an AgentCore Runtime without running its image'],
  ['rollback triggers', 'a new stack has no earlier deployment to return to'],
]

/** The logical name each stack's adjustments are listed under. */
const LABELS = ['foundation', 'edge', 'platform']

/** Rewrite a stack's template in the assembly, named by its new digest so that the CDK publishes that one. */
export function rewriteTemplate(assembly, stack, change) {
  const path = join(assembly, `${stack}.template.json`)
  const template = change(json(path))
  const text = JSON.stringify(template)
  writeFileSync(path, text)
  const digest = createHash('sha256').update(text).digest('hex')
  const assetsPath = join(assembly, `${stack}.assets.json`)
  const assets = json(assetsPath)
  const [before] = Object.entries(assets.files).find(
    ([, { source }]) => source.path === `${stack}.template.json`
  )
  for (const file of [assetsPath, join(assembly, 'manifest.json')]) {
    const next = `${file}.next`
    writeFileSync(next, readFileSync(file, 'utf8').replaceAll(before, digest))
    renameSync(next, file)
  }
  return template
}

/** Why a check failed, or null: what it threw, what the AWS CLI said included. */
const outcome = (check) =>
  check.then(
    (failure) => failure ?? null,
    (error) => `${error.message}${error.errors ? `\n${error.errors.trim()}` : ''}`
  )

/** The CDK CLI, whose progress is shown only when it fails. */
const quietCdk =
  (env) =>
  (...parts) =>
    command('pnpm', ['--filter', '@milo/infra', 'exec', 'cdk', ...parts], { env, errors: true }).catch(
      (error) => {
        throw new Error(`${error.message}\n${error.errors ?? ''}`)
      }
    )

export async function connections(argv) {
  const keep = argv.includes('--keep')
  requireValue(
    argv.every((argument) => argument === '--keep'),
    'Usage: pnpm test:connections [--keep]'
  )
  const started = Date.now()
  const elapsed = () => `+${Math.round((Date.now() - started) / 1000)}s`
  const step = (name) => process.stdout.write(`\n== ${name} (${elapsed()})\n`)
  const namespace = DEFAULT_NAMESPACE
  const region = DEFAULT_REGION
  const names = stackNames(namespace)
  const stackOf = Object.fromEntries(LABELS.map((label) => [label, names[label]]))
  const work = mkdtempSync(join(tmpdir(), 'milo-connections-'))
  const assembly = join(work, 'cdk.out')
  const executables = join(work, 'executables')
  let emulator
  let relay
  const release = async () => {
    await relay?.stop()
    await emulator?.stop()
    rmSync(work, { recursive: true, force: true })
  }
  const interrupted = () => void release().finally(() => process.exit(130))
  process.once('SIGINT', interrupted)
  process.once('SIGTERM', interrupted)
  let done = false
  try {
    step('Starting AWS Emulator, synthesizing the stacks and building the executables')
    const synthesized = async () => {
      // The CDK CLI reads no account for this; the empty credentials keep it from reading the machine's own.
      await quietCdk({
        AWS_PROFILE: undefined,
        AWS_SHARED_CREDENTIALS_FILE: '/dev/null',
        AWS_CONFIG_FILE: '/dev/null',
      })(
        'synth',
        '--quiet',
        '--output',
        assembly,
        '-c',
        `milo:namespace=${namespace}`,
        '-c',
        `milo:region=${region}`
      )
      return Object.fromEntries(
        LABELS.map((label) => [
          label,
          rewriteTemplate(assembly, stackOf[label], (template) => adjust(label, template)),
        ])
      )
    }
    const [running, templates] = await Promise.all([
      startEmulator({ work, region }).then((started) => (emulator = started)),
      synthesized(),
      buildLambdaImage(),
      // The Go build holds this process, so the others start first.
      pause(0).then(() =>
        buildDevelopmentExecutables(
          executables,
          Object.values(GO_FUNCTIONS).map((one) => one.command)
        )
      ),
    ])
    const { aws, env } = clients(running.environment)
    const cdk = quietCdk(env)

    step('Installing Foundation and Edge')
    const functions = Object.fromEntries(
      Object.entries(GO_FUNCTIONS).map(([id, { command }]) => [
        id,
        { command, name: templates.platform.Resources[id].Properties.FunctionName },
      ])
    )
    await Promise.all([
      createQueues(
        aws,
        EMULATOR_ACCOUNT,
        Object.values(functions).map((one) => one.name)
      ),
      ...[region, 'us-east-1'].map((target) =>
        cdk('bootstrap', `aws://${EMULATOR_ACCOUNT}/${target}`, '--app', assembly)
      ),
    ])
    const revision = (await command('git', ['rev-parse', 'HEAD'])).trim()
    const stack = stacks({ aws, cdk, revision, elapsed, app: assembly, wait: () => pause(1000) })
    // Foundation finds Transaction Search turned on, as in a Region other systems use; turning it on is a check
    // of its own (sharedObservability), because its wait for X-Ray takes a minute here.
    await turnOnTransactionSearch(aws, { account: EMULATOR_ACCOUNT, region })
    await Promise.all([
      stack.deploy(names.foundation, region, foundationParameters({}, null)),
      stack.deploy(names.edge, 'us-east-1'),
    ])
    const observability = outcome(
      sharedObservability({ aws, work, stack: names.foundation, template: templates.foundation })
    )

    step('Installing Platform')
    // The schedule invokes the dispatcher as soon as it exists.
    relay = startRelay({ aws, emulator, executables, functions: Object.values(functions) })
    const [edge, foundation] = await Promise.all([
      stack.outputs(names.edge, 'us-east-1'),
      stack.outputs(names.foundation, region),
    ])
    const plan = releasePlan({ revision, deployed: {}, changed: () => null })
    const digest = createHash('sha256').digest('base64')
    requireValue(CODE_SHA256.test(digest), 'The placeholder is not a digest')
    await stack.deploy(
      names.platform,
      region,
      platformParameters({
        plan,
        code: Object.fromEntries(Object.values(LAMBDA_PACKAGES).map((one) => [one.codeSha256, digest])),
        canonicalTable: foundation[CANONICAL_TABLE.output],
        webAcl: edge.WebAclArn,
        operator: 'operator@example.com',
        deployed: null,
        defaults: templateDefaults(templates.platform),
        declared: templateParameters(templates.platform),
      })
    )
    const platform = await stack.outputs(names.platform, region)

    const checks = [...CHECKS, { connection: SHARED_OBSERVABILITY, run: () => observability }]
    step(`Checking ${checks.length} connections`)
    const page = join(work, 'index.html')
    writeFileSync(page, PAGE)
    await aws(
      's3api',
      'put-object',
      '--bucket',
      platform.WebBucket,
      '--key',
      'index.html',
      '--content-type',
      'text/html',
      '--body',
      page
    )
    const installation = {
      aws,
      emulator,
      relay,
      functions,
      foundation,
      platform,
      stacks: names,
      namespace,
      work,
      ca: readFileSync(join(emulator.files, 'ca.pem')),
    }
    const results = await Promise.all(
      checks.map(async ({ connection, run }) => {
        const failure = await outcome(run(installation))
        process.stdout.write(`${failure ? 'BROKEN' : 'ok    '} ${connection} (${elapsed()})\n`)
        return { connection, failure }
      })
    )
    const refused = refusals(emulator.logs())

    step('Differences from AWS')
    for (const { stack: label, what, why } of ADJUSTMENTS)
      process.stdout.write(`adjusted ${stackOf[label]}: ${what}: ${why}\n`)
    for (const [what, why] of SKIPPED) process.stdout.write(`skipped ${what}: ${why}\n`)

    const broken = results.filter((one) => one.failure)
    if (refused.length)
      broken.push({ connection: 'IAM permissions', failure: `refused:\n${refused.join('\n')}` })
    for (const { connection, failure } of broken) process.stdout.write(`\nBROKEN ${connection}\n${failure}\n`)
    // An answer that hid the failure of Milo's code, such as a 502, is explained by the code's own.
    const failed = relay.exchanges.filter((one) => one.failed)
    if (broken.length)
      for (const { name, answer } of failed)
        process.stdout.write(
          `\n${name} failed: ${JSON.stringify(answer)}\n${relay.logs(name).slice(-1500)}\n`
        )
    requireValue(
      broken.length === 0,
      `${broken.length} broken: ${broken.map((one) => one.connection).join('; ')}`
    )
    done = true
    step(`Every connection works`)
  } finally {
    process.off('SIGINT', interrupted)
    process.off('SIGTERM', interrupted)
    if (keep && emulator) {
      await relay?.stop()
      process.stdout.write(`\nThe emulator ${emulator.name} is kept. To reach it from a shell:\n`)
      for (const [name, value] of Object.entries(emulator.environment))
        process.stdout.write(value === undefined ? `unset ${name}\n` : `export ${name}=${value}\n`)
      process.stdout.write(`To remove it: docker rm --force --volumes ${emulator.name}; rm -r ${work}\n`)
    } else {
      if (!done && emulator) process.stdout.write('\nRun again with --keep to look into the emulator.\n')
      await release()
    }
  }
}

main(import.meta.url, connections)
