// An AWS account of the installation test: one AWS Emulator, and Milo's installation, removal and CI commands run
// against it as an operator runs them against AWS. The commands are the released ones: only their AWS clients, their
// clock and the directory they synthesize into are given to them, and what the emulator cannot do is stood in for
// (`STAND_INS`).
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs'
import { basename, join } from 'node:path'
import { ROOT, requireValue } from '../cloud/common.mjs'
import { clients, command, pause } from '../cloud/deploy/shell.mjs'
import { quietCdk, rewriteTemplate } from '../connections/assembly.mjs'
import { refusals } from '../connections/checks.mjs'
import { EMULATOR_ACCOUNT, startEmulator } from '../connections/emulator.mjs'
import { turnOnTransactionSearch } from '../connections/observability.mjs'
import { startRelay } from '../connections/relay.mjs'
import { documentedActions } from './permissions.mjs'

/** What the test answers in the place of AWS, and why. Everything else the commands call is the emulator's. */
export const STAND_INS = [
  [
    'the image and Lambda zip builds',
    'the emulator has no ARM64 CodeBuild; the test stores a placeholder under every name and digest the builder would',
  ],
  [
    "the Code Runtime's readiness answer",
    'the emulator records an AgentCore Runtime without running its image',
  ],
  ['the inference profile of the model', "the emulator's Bedrock has no cross-Region inference profile"],
  [
    'the executables of the release an update starts from',
    "every function runs the working tree's, whatever release installed it; a call IAM refuses before the update, or a setting a function misses, can come from that",
  ],
  [
    'the template of a stack whose first change set never ran',
    "AWS answers an empty one, the emulator the change set's",
  ],
  [
    'the choice of what an update builds',
    'the working tree is no commit, so its update builds and deploys every component',
  ],
  [
    'the monitoring time of the rollback triggers',
    'the emulator waits it out as CloudFormation does, ten minutes for each update',
  ],
  [
    "the deletion of the installation agent's user when an update turns the agent off",
    'the emulator sends a custom resource no Delete event when an update removes it; the removal of the whole installation does, and is tested',
  ],
  [
    'what runs after a rollback',
    "the emulator's rollback changes values the template has as constants, such as the schedule's rate; that the command reports the rollback and that the earlier release, options and data are back is tested. It also removes what an update drops before the alarms were watched, where CloudFormation waits, so an update that drops a log group is not rolled back here, and it publishes the earlier version of a function again, with the configuration of the moment, where CloudFormation goes back to the one it kept",
  ],
  [
    'the commit and the branch names the development CI starts a build with',
    "the emulator starts the build without its event's input; that a build starts is tested",
  ],
]
const LABELS = ['foundation', 'edge', 'platform']
/** The commands' calls that the emulator answers without the permission, or that the test answers: IAM is asked first. */
const ASKED = {
  'cloudwatch describe-alarms': 'cloudwatch:DescribeAlarms',
  's3api get-bucket-location': 's3:GetBucketLocation',
  'ecr describe-repositories': 'ecr:DescribeRepositories',
  'codebuild start-build': 'codebuild:StartBuild',
  'codebuild batch-get-builds': 'codebuild:BatchGetBuilds',
  'bedrock get-inference-profile': 'bedrock:GetInferenceProfile',
  'bedrock-agentcore invoke-agent-runtime': 'bedrock-agentcore:InvokeAgentRuntime',
}
/** The tables of the installation guide that say what the principals of `cloud:deploy` and `cloud:destroy` need. */
const GUIDE = 'docs/installation.md'
const DEPLOYING = '### Permissions of the deploying principal'
const REMOVING = '## Removal'
/** The roles of the CDK environments the guide lets the deploying principal take. */
const CDK_ROLES = ['deploy', 'file-publishing'].map(
  (name) => `arn:aws:iam::${EMULATOR_ACCOUNT}:role/cdk-hnb659fds-${name}-role-*`
)

/**
 * A release of Milo: the checkout its commands run from, its modules and the commit it deploys. The working tree is no
 * commit, so it deploys as one of its own (`revision`), which every deployed component differs from.
 */
export async function release(root, revision) {
  const load = (path) => import(join(root, path))
  const [deploy, destroy, shell, config, packages, template, checks] = await Promise.all(
    [
      'scripts/cloud/deploy.mjs',
      'scripts/cloud/destroy.mjs',
      'scripts/cloud/deploy/shell.mjs',
      'packages/infra/src/config.ts',
      'packages/infra/src/lambda-packages.ts',
      'scripts/connections/template.mjs',
      'scripts/connections/checks.mjs',
    ].map(load)
  )
  return { root, revision, ...deploy, ...destroy, ...shell, ...config, ...packages, ...template, ...checks }
}

/** The release of the working tree. */
export const workingTree = () => release(ROOT, createHash('sha1').update('the working tree').digest('hex'))

/** The release of `commit`, from a copy of its files in `directory` with the dependencies installed here. */
export async function releaseOf(commit, directory) {
  const revision = (await command('git', ['rev-parse', '--verify', `${commit}^{commit}`])).trim()
  mkdirSync(directory)
  const archive = `${directory}.tar`
  await command('git', ['archive', '--format=tar', '--output', archive, revision, '.'])
  await command('tar', ['-xf', archive, '-C', directory])
  for (const path of ['.', 'packages/core', 'packages/runner', 'packages/infra'])
    symlinkSync(join(ROOT, path, 'node_modules'), join(directory, path, 'node_modules'))
  const loaded = await release(directory, revision)
  requireValue(loaded.serverFunctions, `${commit} is older than the releases this test can update from`)
  return loaded
}

const stackOutputs = (stack) =>
  Object.fromEntries((stack.Outputs ?? []).map((output) => [output.OutputKey, output.OutputValue]))

/**
 * Start an account of its own in `work`, empty until `prepare`. `executables` holds Milo's server commands, which every
 * installed function runs, whatever release installed it.
 */
export async function openAccount({ work, executables, region }) {
  const emulator = await startEmulator({ work, region })
  const { aws, find, env } = clients(emulator.environment)
  const functions = new Map()
  const installed = new Map()
  const principals = {}
  let relay = null
  /** Serve every function the account has or is about to get, each with the environment of its next event. */
  const serve = async () => {
    await relay?.stop()
    relay = null
    relay = await startRelay({ emulator, region, executables, functions: [...functions.values()] })
  }
  /**
   * The clients of a new IAM user with `statements` and no other permission. `asked` asks IAM before a call of `ASKED`
   * and refuses it as AWS would.
   */
  const userWith = async (name, statements) => {
    const user = ['--user-name', name]
    const { Arn } = (await aws('iam', 'create-user', ...user)).User
    const policy = JSON.stringify({
      Version: '2012-10-17',
      Statement: statements.map((one) => ({ Effect: 'Allow', ...one })),
    })
    await aws('iam', 'put-user-policy', ...user, '--policy-name', 'documented', '--policy-document', policy)
    const { AccessKey } = await aws('iam', 'create-access-key', ...user)
    const asked =
      (call) =>
      async (...parts) => {
        const action = ASKED[parts.slice(0, 2).join(' ')]
        if (action) {
          const question = ['--policy-source-arn', Arn, '--action-names', action]
          const [{ EvalDecision }] = (await aws('iam', 'simulate-principal-policy', ...question))
            .EvaluationResults
          requireValue(EvalDecision === 'allowed', `The ${name} user may not ${action}`)
        }
        return call(...parts)
      }
    const own = clients({
      ...emulator.environment,
      AWS_ACCESS_KEY_ID: AccessKey.AccessKeyId,
      AWS_SECRET_ACCESS_KEY: AccessKey.SecretAccessKey,
    })
    return { ...own, asked }
  }
  /**
   * Give the account the principals that run the working tree's commands, each with what the installation guide says it
   * needs. `used` is an account other applications deploy to: its CDK environments exist and the Region's Transaction
   * Search is on. Without it, Milo's first installation makes them, which takes a minute longer.
   */
  const prepare = async ({ used = true } = {}) => {
    const guide = readFileSync(join(ROOT, GUIDE), 'utf8')
    const calls = (heading) => ({ Action: documentedActions(guide, heading), Resource: '*' })
    const deploying = [calls(DEPLOYING), { Action: 'sts:AssumeRole', Resource: CDK_ROLES }]
    const removing = [calls(REMOVING)]
    const environments = used ? [...new Set([region, 'us-east-1'])] : []
    await Promise.all([
      userWith('deploying', deploying).then((user) => (principals.deploying = user)),
      userWith('removing', removing).then((user) => (principals.removing = user)),
      used && turnOnTransactionSearch(aws, { account: EMULATOR_ACCOUNT, region }),
      // Beside no `cdk.json`, the CDK CLI has no application to synthesize first.
      ...environments.map((target) =>
        command(
          'bun',
          [
            '--bun',
            'packages/infra/node_modules/.bin/cdk',
            'bootstrap',
            `aws://${EMULATOR_ACCOUNT}/${target}`,
          ],
          { env, errors: true }
        )
      ),
    ])
  }

  const stack = async (name, at = region) =>
    (await find('cloudformation', 'describe-stacks', '--stack-name', name, '--region', at))?.Stacks?.[0] ??
    null
  const outputs = async (name, at) => stackOutputs(await stack(name, at))
  const parameters = async (name, at) =>
    Object.fromEntries(
      ((await stack(name, at))?.Parameters ?? []).map((one) => [one.ParameterKey, one.ParameterValue])
    )
  /** The physical ID of every resource of a stack by its logical ID. */
  const resources = async (name, at = region) =>
    Object.fromEntries(
      (
        await aws('cloudformation', 'list-stack-resources', '--stack-name', name, '--region', at)
      ).StackResourceSummaries.map((one) => [one.LogicalResourceId, one.PhysicalResourceId])
    )

  /** What the account's builder leaves for a release: each zip with its SHA-256, each image under its commit. */
  const build = async (given, foundation, { revision, images, zips }) => {
    const file = (name, text) => {
      const path = join(work, `${name}-${revision}`)
      writeFileSync(path, text)
      return path
    }
    await Promise.all([
      ...zips.map((zip) =>
        aws(
          's3api',
          'put-object',
          '--bucket',
          foundation.BuildSourceBucket,
          '--key',
          given.lambdaPackageKey(zip, revision),
          '--checksum-algorithm',
          'SHA256',
          '--body',
          file(zip, `${zip} of ${revision}`)
        )
      ),
      ...images.map(async (image) => {
        const uri = foundation[`${image}RepositoryUri`]
        const at = ['--repository-name', uri.slice(uri.indexOf('/') + 1)]
        const text = JSON.stringify({ architecture: 'arm64', os: 'linux', config: { Labels: { revision } } })
        const digest = `sha256:${createHash('sha256').update(text).digest('hex')}`
        const { uploadId } = await aws('ecr', 'initiate-layer-upload', ...at)
        const upload = [...at, '--upload-id', uploadId]
        const bytes = ['--part-first-byte', '0', '--part-last-byte', String(text.length - 1)]
        await aws(
          'ecr',
          'upload-layer-part',
          ...upload,
          ...bytes,
          '--layer-part-blob',
          `fileb://${file(image, text)}`
        )
        await aws('ecr', 'complete-layer-upload', ...upload, '--layer-digests', digest)
        const mediaType = 'application/vnd.docker.distribution.manifest.v2+json'
        const config = {
          mediaType: 'application/vnd.docker.container.image.v1+json',
          size: text.length,
          digest,
        }
        const manifest = JSON.stringify({ schemaVersion: 2, mediaType, config, layers: [] })
        await aws('ecr', 'put-image', ...at, '--image-tag', revision, '--image-manifest', manifest)
      }),
    ])
  }

  /**
   * Run the release's `cloud:deploy` with `argv`. Answers what it printed, the error it ended with or null, and the
   * builds it asked for. `monitoring` is the minutes CloudFormation watches the rollback triggers after an update,
   * `during` runs at each read of a stack the command waits for, `calling` before each call to AWS with its words, and
   * `change` changes a synthesized template, as a release that did would. The command runs as the principal the installation guide describes, or with
   * `administrator` as one that may do everything: a first installation in an account without CDK environments makes
   * them, and another release has a guide of its own.
   */
  const deploy = async (
    given,
    argv = [],
    { administrator = false, monitoring = 0, during = () => {}, calling = () => {}, change = () => {} } = {}
  ) => {
    const { namespace } = { namespace: given.DEFAULT_NAMESPACE, ...options(argv) }
    const names = given.stackNames(namespace)
    const before = installed.get(namespace)
    const assembly = join(mkdtempSync(join(work, 'assembly-')), 'cdk.out')
    const own = administrator
      ? { ...clients(emulator.environment), asked: (call) => call }
      : principals.deploying
    const cli = quietCdk(own.env, given.command)
    const printed = []
    const builds = []
    const cdk = async (...parts) => {
      // The command's own `cdk.out` belongs to the checkout; its templates here are changed for the emulator.
      const changed = parts.map((part, index) => {
        if (parts[index - 1] === '--app') return assembly
        return parts[index - 1] === '--monitoring-time-minutes' ? String(monitoring) : part
      })
      if (parts[0] !== 'synth') return cli(...changed)
      await cli(...changed, '--output', assembly)
      for (const label of LABELS)
        rewriteTemplate(assembly, names[label], (template) => {
          change(label, template)
          given.adjust(label, template)
          if (label !== 'platform') return template
          // The adjustment names the functions of the deployment steps, in every namespace alike.
          for (const { Type, Properties } of Object.values(template.Resources))
            if (Type === 'AWS::Lambda::Function' && /^connections-/.test(Properties.FunctionName ?? ''))
              Properties.FunctionName = `${namespace}-${Properties.FunctionName}`
          installed.set(namespace, given.serverFunctions(template))
          for (const one of Object.values(installed.get(namespace))) functions.set(one.name, one)
          return template
        })
      // The stacks call the functions as soon as they exist.
      await serve()
    }
    const answering = async (...parts) => {
      const [service, action] = parts
      await calling(...parts)
      if (action === 'get-template') {
        const [name, at] = ['--stack-name', '--region'].map((option) => parts[parts.indexOf(option) + 1])
        if ((await stack(name, at))?.StackStatus === 'REVIEW_IN_PROGRESS') return { TemplateBody: '' }
      }
      if (service !== 'codebuild') return own.aws(...parts)
      if (action === 'batch-get-builds')
        return { builds: [{ buildStatus: 'SUCCEEDED', currentPhase: 'COMPLETED' }] }
      requireValue(action === 'start-build', `Unexpected call: ${parts.join(' ')}`)
      const asked = (name) =>
        parts.find((part) => part.startsWith(`name=${name},`))?.match(/value=([^,]*)/)[1] ?? ''
      const list = (name) => asked(name).split(' ').filter(Boolean)
      const request = {
        revision: asked('MILO_REVISION'),
        images: list('MILO_COMPONENTS'),
        zips: list('MILO_ZIPS'),
      }
      builds.push(request)
      await build(given, await outputs(names.foundation), request)
      return { build: { id: `stand-in-${builds.length}` } }
    }
    const error = await given
      .deploy(argv, {
        makeClients: () => ({
          ...own,
          aws: own.asked(answering),
          find: own.asked(own.find),
          cdk,
          probe: own.asked(async (...parts) =>
            parts[1] === 'get-inference-profile' ? { status: 'ACTIVE' } : own.probe(...parts)
          ),
        }),
        run: async (program, args) => {
          if (program === 'git') return args[0] === 'status' ? '' : `${given.revision}\n`
          requireValue(args[1] === 'invoke-agent-runtime', `Unexpected program: ${program} ${args.join(' ')}`)
          const ready = JSON.stringify({ error: null, readiness: { runtime: true } })
          await own.asked(async () => writeFileSync(args.at(-1), ready))(...args)
          return ''
        },
        prepare: async ({ work: inputs }) => writeFileSync(join(inputs, 'context'), 'the build inputs'),
        read: (path) => JSON.parse(readFileSync(join(assembly, basename(path)), 'utf8')),
        wait: async () => {
          await during()
          await pause(1000)
        },
        write: (text) => printed.push(text),
      })
      .then(
        () => null,
        (failure) => failure
      )
    const failed = failures(relay)
    // Nothing was installed, or the earlier deployment runs again.
    if (error && before) installed.set(namespace, before)
    // A function's next event comes with the environment this deployment gave it.
    if (relay) await serve()
    return { output: printed.join(''), error, builds, failed }
  }

  /** Run the release's `cloud:destroy` with `argv`, as the principal the installation guide describes. */
  const destroy = async (given, argv = []) => {
    const printed = []
    const own = principals.removing
    const answer = await given
      .destroy(argv, {
        aws: own.asked(own.aws),
        find: own.asked(own.find),
        region,
        prompt: async () => '',
        wait: () => pause(1000),
        write: (line) => printed.push(line),
      })
      .then(
        (result) => ({ ...result, error: null }),
        (error) => ({ error })
      )
    return {
      output: printed.join('\n'),
      failed: failures(relay),
      // Taken from the relay, so that the checks after a removal need events of their own.
      exchanges: relay?.exchanges.splice(0) ?? [],
      ...answer,
    }
  }

  /** The connections of a namespace's installation that do not work (../connections/checks.mjs). */
  const brokenConnections = async (given, namespace = given.DEFAULT_NAMESPACE) => {
    const stacks = given.stackNames(namespace)
    const [foundation, platform] = await Promise.all([outputs(stacks.foundation), outputs(stacks.platform)])
    const page = join(work, 'index.html')
    writeFileSync(page, given.PAGE)
    const object = ['--bucket', platform.WebBucket, '--key', 'index.html', '--content-type', 'text/html']
    await aws('s3api', 'put-object', ...object, '--body', page)
    return given.brokenConnections(
      given.CHECKS,
      {
        aws,
        emulator,
        relay,
        functions: installed.get(namespace),
        foundation,
        platform,
        stacks,
        namespace,
        work: mkdtempSync(join(work, 'checks-')),
        ca: readFileSync(join(emulator.files, 'ca.pem')),
      },
      () => {}
    )
  }

  let closed
  return {
    prepare,
    aws,
    find,
    env,
    emulator,
    region,
    work,
    stack,
    outputs,
    parameters,
    resources,
    /** Milo's functions of a namespace's installation: the name and the executable of each. */
    functions: (namespace) => Object.values(installed.get(namespace)),
    deploy,
    destroy,
    brokenConnections,
    refusals: () => refusals(emulator.logs()),
    /** Stop all of it, once however often it is called. */
    close: () =>
      (closed ??= (async () => {
        await relay?.stop()
        await emulator.stop()
      })()),
  }
}

/** The values of the `--name value` options in `argv`. */
const options = (argv) =>
  Object.fromEntries(
    argv.flatMap((value, index) =>
      argv[index - 1]?.startsWith('--') ? [[argv[index - 1].slice(2), value]] : []
    )
  )

/** What Milo's own code answered when it failed, with the end of its log, and what ended the relay, if anything did. */
const failures = (relay) => [
  ...(relay?.exchanges ?? [])
    .filter((one) => one.failed)
    .map(({ name, answer }) => `${name} failed: ${JSON.stringify(answer)}\n${relay.logs(name).slice(-1500)}`),
  ...(relay?.failure() ? [`The test's relay ended: ${relay.failure().stack}`] : []),
]
