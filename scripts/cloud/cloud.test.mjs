import { afterAll as after, afterEach, test, vi } from 'vitest'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  writeFileSync,
  readFileSync,
  readdirSync,
  existsSync,
  rmSync,
} from 'node:fs'
import { availableParallelism, homedir, totalmem } from 'node:os'
import { join, dirname, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { LAMBDA_PACKAGES } from '../../packages/infra/src/lambda-packages.ts'
import { IMAGES, ROOT, hash, json } from './common.mjs'
import { RELEASED, RUST_VERSION } from './build-server.mjs'
import { buildInput, prepareContext, verifyContext } from './context.mjs'
import { validateImage, buildArguments } from './build-image.mjs'
import { prepareTools, verifyTools } from './tools-context.mjs'
import { assemblyManifest } from './synth-manifest.mjs'
import { operatorCommands, verifyRelease } from './verify-release.mjs'
import { ensureCdkEnvironment, preflightRegion, probeRuntime, stackCreated } from './deploy/checks.mjs'

const local = fileURLToPath(new URL('./.local/', import.meta.url))
mkdirSync(local, { recursive: true })
const root = mkdtempSync(join(local, 'cloud-test-'))
after(() => rmSync(root, { recursive: true, force: true }))
afterEach(() => void vi.unstubAllEnvs())
const revision = 'a'.repeat(40)
const configurationRevision = 'b'.repeat(40)
const account = '0'.repeat(12)
const region = 'us-east-1'
const put = (path, content) => {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, content)
}

test('filtered build context excludes user configuration and rejects modified/extra inputs', () => {
  const workspace = join(root, 'workspace')
  const files = [
    'server/Cargo.toml',
    'server/crates/api/src/main.rs',
    'server/crates/api/src/user.env',
    'package.json',
    '.env',
    '.aws/credentials',
  ]
  for (const file of files) put(join(workspace, file), file === 'package.json' ? '{}' : 'fixture')
  const git = (args) =>
    args[0] === 'rev-parse' ? revision : args[0] === 'status' ? '' : files.join('\0') + '\0'
  const out = join(root, 'context')
  const manifest = prepareContext(workspace, out, revision, git)
  assert.deepEqual(
    manifest.files.map((file) => file.path),
    ['server/Cargo.toml', 'server/crates/api/src/main.rs']
  )
  assert.equal(verifyContext(out).sourceCommit, revision)
  assert.equal(existsSync(join(out, '.env')), false)
  put(join(out, 'user.env'), 'not a real credential')
  assert.throws(() => verifyContext(out), /Unexpected context input/)
  for (const file of [
    'server/crates/api/data/.env.production',
    'server/crates/api/data/key.pem',
    'packages/runner/node_modules/index.js',
    'scripts/cloud/.local/proof.json',
  ])
    assert.equal(buildInput(file), false)
  // Every image and zip is built from the server's workspace and the Code Runtime's own files: no Node.js
  // workspace or package source enters the context.
  for (const file of [
    'package.json',
    'bun.lock',
    'bunfig.toml',
    'tsconfig.base.json',
    'packages/core/src/model.ts',
    'packages/runner/src/remote-contract.ts',
    'packages/runner/package.json',
  ])
    assert.equal(buildInput(file), false, file)
  for (const file of [
    'tools.lock.json',
    'packages/runner/AgentCore.Dockerfile',
    'packages/runner/assets/ontology-check.mjs',
  ])
    assert.equal(buildInput(file), true, file)
  // The image builder runs the build script and its image probe from the uploaded context.
  for (const file of ['scripts/cloud/build-image.mjs', 'scripts/cloud/probe-image.cjs'])
    assert.equal(buildInput(file), true)
  // The server builds from its workspace, sources and embedded documents; its tests and fixtures stay out, and so do
  // what clippy reads, the crate that only checks the others, and cargo's configuration, which could change how a
  // release is compiled.
  for (const file of [
    'server/Cargo.toml',
    'server/Cargo.lock',
    'server/rust-toolchain.toml',
    'server/crates/rt-app/Cargo.toml',
    'server/crates/rt-app/build.rs',
    'server/crates/rt-app/src/lib.rs',
    'server/crates/persistence/src/bin/local-setup.rs',
    'server/crates/tz/data/zones.json',
    'server/crates/rt-sandbox/data/hook-runner.js',
    'server/crates/cruntime/schema/runtimeInput.json',
    'server/crates/cruntime/answers/planOutput.json',
    'server/crates/cstore/schema/definitions/Analysis.json',
  ])
    assert.equal(buildInput(file), true, file)
  for (const file of [
    'server/.cargo/config.toml',
    'server/clippy.toml',
    'server/crates/domain/clippy.toml',
    'server/crates/architecture/Cargo.toml',
    'server/crates/architecture/src/lib.rs',
    'server/crates/architecture/tests/it/layers.rs',
    'server/crates/rt-app/.cargo/config.toml',
    'server/crates/rt-app/src/runtime_tests.rs',
    'server/crates/rt-app/src/runtime/tests.rs',
    'server/crates/rt-app/src/tests/fixtures.rs',
    'server/crates/rt-app/tests/it/main.rs',
    'server/crates/rt-app/examples/demo.rs',
    'server/crates/rt-prompts/testdata/typescript-prompts.json',
    'server/crates/rt-app/schema/runtimeInput.json',
    'server/crates/rt-app/data/config.json',
    'server/crates/cruntime/schema/../../../../.env',
    'server/target/release/api',
  ])
    assert.equal(buildInput(file), false, file)
  put(join(out, 'server/crates/api/src/main.rs'), 'changed')
  assert.throws(() => verifyContext(out), /Changed context input/)
})

/** The files `source` of a crate names for a build without tests: the modules it declares and what it embeds. */
function namedFiles(source, root) {
  // An example in a comment names no file of the crate.
  const text = readFileSync(source, 'utf8').replace(/^[ \t]*\/\/.*$/gm, '')
  const directory = dirname(source)
  // A crate's root and a `mod.rs` keep their modules beside them, any other module in a directory of its name.
  const modules = root || source.endsWith('/mod.rs') ? directory : source.slice(0, -'.rs'.length)
  const declared = [...text.matchAll(/^[ \t]*((?:#\[[^\n]*\]\s*)*)(?:pub(?:\([^)]*\))? )?mod (\w+);/gm)]
    .filter(([, attributes]) => !attributes.includes('cfg(test)'))
    .map(([, attributes, name]) => {
      const path = /path = "([^"]+)"/.exec(attributes)?.[1]
      if (path) return join(directory, path)
      const file = join(modules, `${name}.rs`)
      return existsSync(file) ? file : join(modules, name, 'mod.rs')
    })
  const embedded = [...text.matchAll(/include(?:_str|_bytes)?!\(\s*"([^"]+)"/g)].map(([, path]) =>
    join(directory, path)
  )
  return { declared, embedded }
}

test('the release context holds every file the server builds from', () => {
  const inputs = join(root, 'server-inputs')
  const server = join(ROOT, 'server')
  const listed = readdirSync(join(server, 'crates'), { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => relative(ROOT, join(entry.parentPath, entry.name)))
  for (const file of ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml']) listed.push(`server/${file}`)
  for (const file of listed.filter(buildInput)) put(join(inputs, file), readFileSync(join(ROOT, file)))
  // Cargo reads the workspace whole, so a crate that lacks its manifest or its source stops here.
  const { packages } = JSON.parse(
    execFileSync('cargo', ['metadata', '--format-version', '1', '--no-deps', '--offline', '--locked'], {
      cwd: join(inputs, 'server'),
      encoding: 'utf8',
      maxBuffer: 64 * 1024 * 1024,
    })
  )
  const missing = []
  const embeds = []
  const read = (source, isRoot) => {
    if (!existsSync(source)) return missing.push(relative(inputs, source))
    const { declared, embedded } = namedFiles(source, isRoot)
    embeds.push(...embedded)
    missing.push(...embedded.filter((file) => !existsSync(file)).map((file) => relative(inputs, file)))
    for (const module of declared) read(module, false)
  }
  // A crate that serves tests alone may embed a recording, which the context leaves out: no release compiles it.
  const compiled = new Map()
  const compile = (crate) => {
    if (!crate || compiled.has(crate.name)) return
    compiled.set(crate.name, crate)
    for (const { name, kind } of crate.dependencies)
      if (kind !== 'dev') compile(packages.find((other) => other.name === name))
  }
  for (const command of RELEASED)
    compile(
      packages.find(({ targets }) => targets.some(({ name, kind }) => name === command && kind[0] === 'bin'))
    )
  for (const { targets } of compiled.values()) for (const target of targets) read(target.src_path, true)
  assert.ok(compiled.size > RELEASED.length && embeds.length > 0)
  assert.deepEqual(missing, [])
})

test('a dirty or different checkout cannot become a source-commit image context', () => {
  const output = join(root, 'not-created')
  assert.throws(
    () =>
      prepareContext(root, output, revision, (args) =>
        args[0] === 'rev-parse' ? revision : ' M package.json'
      ),
    /Commit\/review/
  )
  assert.equal(existsSync(output), false)
  assert.throws(() => prepareContext(root, output, revision, () => 'c'.repeat(40)), /checked-out commit/)
})

test('a Milo directory inside a larger repository exports its own paths and ignores other projects’ changes', () => {
  const top = join(root, 'monorepo')
  const milo = join(top, 'tools', 'milo')
  const at = (...args) =>
    execFileSync('git', ['-C', top, '-c', 'user.email=t@example.test', '-c', 'user.name=t', ...args], {
      encoding: 'utf8',
    }).trim()
  put(join(milo, 'server/Cargo.toml'), '[workspace]\n')
  put(join(milo, 'server/crates/api/src/main.rs'), 'fn main() {}\n')
  put(join(top, 'other/server/Cargo.toml'), '[workspace]\n')
  at('init', '--quiet', '--initial-branch=main')
  at('add', '-A')
  at('commit', '--quiet', '-m', 'projects')
  const head = at('rev-parse', 'HEAD')
  put(join(top, 'other/notes.md'), 'work in progress\n')
  const manifest = prepareContext(milo, join(root, 'monorepo-context'), head)
  assert.deepEqual(
    manifest.files.map((file) => file.path),
    ['server/Cargo.toml', 'server/crates/api/src/main.rs']
  )
  put(join(milo, 'server/crates/api/src/extra.rs'), '\n')
  assert.throws(() => prepareContext(milo, join(root, 'monorepo-dirty'), head), /Commit\/review/)
  assert.equal(existsSync(join(root, 'monorepo-dirty')), false)
})

test('Runtime tools are bound to the exact lock commit/tag and preserve the reviewed plugins and license', () => {
  const checkout = join(root, 'tool-checkout')
  const lockPath = join(root, 'tools.lock.json')
  const lock = {
    repository: 'https://github.com/haandol/alps-writer-plugins.git',
    version: '1.2.3',
    tag: 'v1.2.3',
    commit: 'c'.repeat(40),
    plugins: ['adr-writer', 'ontology-writer'],
  }
  put(lockPath, JSON.stringify(lock))
  const files = [
    'LICENSE',
    ...lock.plugins.map((name) => `plugins/${name}/.codex-plugin/plugin.json`),
    'plugins/adr-writer/user.env',
  ]
  for (const file of files)
    put(
      join(checkout, file),
      file.endsWith('plugin.json') ? JSON.stringify({ version: lock.version }) : 'fixture'
    )
  const git = (args) =>
    args[0] === 'rev-parse'
      ? lock.commit
      : args[0] === 'remote'
        ? lock.repository
        : args[0] === 'status'
          ? ''
          : files.join('\0') + '\0'
  const out = join(root, 'tool-context')
  const proof = prepareTools(checkout, out, lockPath, git)
  assert.equal(proof.commit, lock.commit)
  assert.equal(proof.lockSha256, hash(readFileSync(lockPath)))
  assert.equal(verifyTools(out, lockPath).toolsVersion, lock.version)
  assert.equal(existsSync(join(out, 'plugins/adr-writer/user.env')), false)
  assert.throws(
    () => prepareTools(checkout, join(root, 'wrong-tools'), lockPath, () => revision),
    /commit differs/
  )
  put(join(out, 'plugins/adr-writer/.codex-plugin/plugin.json'), JSON.stringify({ version: '0.12.0' }))
  assert.throws(() => verifyTools(out, lockPath), /Changed tool context/)
})

test('both local image build commands pin ARM64/revision, use BuildKit without attestations and take the built executables', () => {
  for (const component of ['worker', 'runtime']) {
    const args = buildArguments('/context', component, revision, `milo-${component}:${revision}`, {
      executables: '/executables',
      tools: '/tools',
    })
    assert.deepEqual(args.slice(0, 4), ['build', '--platform', 'linux/arm64', '--pull=false'])
    assert.ok(args.includes(`MILO_REVISION=${revision}`))
    assert.ok(args.includes(`org.opencontainers.image.revision=${revision}`))
    assert.equal(args.includes('--push'), false)
    // A single image manifest, never an index Lambda would refuse.
    assert.ok(args.includes('--provenance=false') && args.includes('--sbom=false'))
    assert.ok(args.includes('milo-executables=/executables'))
    if (component === 'runtime') {
      assert.ok(args.includes('milo-tools=/tools'))
      assert.ok(args.includes('/context/packages/runner/AgentCore.Dockerfile'))
      // The release image, not the development one.
      assert.deepEqual(args.slice(args.indexOf('--target'), args.indexOf('--target') + 2), [
        '--target',
        'runtime',
      ])
    } else {
      assert.equal(args.includes('milo-tools=/tools'), false)
      assert.ok(args.includes('/context/server/Control.Dockerfile'))
      assert.equal(args.includes('--target'), false)
    }
  }
})

test('local image proof requires ARM64, the exact entrypoint and revision, and no credential environment', () => {
  const image = {
    Id: `sha256:${'d'.repeat(64)}`,
    Os: 'linux',
    Architecture: 'arm64',
    Config: {
      Labels: { 'org.opencontainers.image.revision': revision },
      Cmd: ['/opt/milo/bin/dispatcher'],
      WorkingDir: '/var/task',
      Env: ['NODE_ENV=production'],
    },
  }
  assert.equal(validateImage(image, 'worker', revision), image.Id)
  assert.throws(() => validateImage({ ...image, Architecture: 'amd64' }, 'worker', revision), /ARM64/)
  assert.throws(
    () => validateImage({ ...image, Config: { ...image.Config, Cmd: ['sh'] } }, 'worker', revision),
    /command/
  )
  assert.throws(
    () =>
      validateImage(
        { ...image, Config: { ...image.Config, Env: ['AWS_SECRET_ACCESS_KEY=fixture'] } },
        'worker',
        revision
      ),
    /Credential/
  )
})

test('synthesized manifest hashes templates, retains data and never reports AWS readiness', () => {
  const directory = join(root, 'assembly')
  put(join(directory, 'manifest.json'), JSON.stringify({ version: '1' }))
  for (const name of ['MiloFoundation', 'MiloPlatform', 'MiloEdge'])
    put(
      join(directory, `${name}.template.json`),
      JSON.stringify({
        Resources: {
          Store: {
            Type: 'AWS::DynamoDB::Table',
            Properties: {
              DeletionProtectionEnabled: true,
              PointInTimeRecoverySpecification: { PointInTimeRecoveryEnabled: true },
            },
            DeletionPolicy: 'Retain',
            UpdateReplacePolicy: 'Retain',
          },
        },
      })
    )
  const manifest = assemblyManifest(directory, revision, configurationRevision)
  assert.equal(manifest.templates.length, 3)
  assert.equal(manifest.awsVerification, 'not-run')
  assert.equal(manifest.existingResourceAdoption, 'not-verified')
  const changed = JSON.parse(readFileSync(join(directory, 'MiloFoundation.template.json'), 'utf8'))
  changed.Resources.Store.DeletionPolicy = 'Delete'
  put(join(directory, 'MiloFoundation.template.json'), JSON.stringify(changed))
  assert.throws(() => assemblyManifest(directory, revision, configurationRevision), /Missing retention/)
  // A canonical table without deletion protection or point-in-time recovery is refused as well.
  changed.Resources.Store.DeletionPolicy = 'Retain'
  for (const unsafe of [
    { ...changed.Resources.Store.Properties, DeletionProtectionEnabled: false },
    { DeletionProtectionEnabled: true },
  ]) {
    changed.Resources.Store.Properties = unsafe
    put(join(directory, 'MiloFoundation.template.json'), JSON.stringify(changed))
    assert.throws(
      () => assemblyManifest(directory, revision, configurationRevision),
      /requires deletion protection and point-in-time recovery/
    )
  }
})

function releaseFixture() {
  const lambdaArn = (name) => `arn:aws:lambda:${region}:${account}:function:${name}`
  const dispatcher = { aliasArn: `${lambdaArn('milo-dispatcher')}:live`, version: '4' }
  const conductorStep = { aliasArn: `${lambdaArn('milo-conductor-step')}:live`, version: '6' }
  const stateMachine = {
    arn: `arn:aws:states:${region}:${account}:stateMachine:milo-conductor`,
    roleArn: `arn:aws:iam::${account}:role/milo-conductor-machine`,
  }
  const schedule = {
    name: 'milo-dispatch',
    group: 'milo',
    roleArn: `arn:aws:iam::${account}:role/milo-dispatch-schedule`,
  }
  const announcementRule = { name: 'MiloPlatform-DispatchOnChange-test', namespace: 'milo' }
  // The conductor-end rule's name is generated by CloudFormation; no expectation names it.
  const conductorEndRule = 'MiloPlatform-DispatchOnConductorEnd-test'
  const controlRole = `arn:aws:iam::${account}:role/milo-control-steps`
  const runtime = {
    arn: `arn:aws:bedrock-agentcore:${region}:${account}:runtime/milo_code-test`,
    qualifier: 'DEFAULT',
    version: '7',
  }
  const expected = {
    version: 1,
    region,
    account,
    configurationRevision,
    dispatcher,
    conductorStep,
    stateMachine,
    schedule,
    announcementRule,
    runtime,
    ingress: {
      distributionId: 'E1TESTDISTRIBUTION',
      webAclArn: `arn:aws:wafv2:us-east-1:${account}:global/webacl/milo-cloudfront/0123abcd-test`,
    },
    api: {
      aliasArn: `${lambdaArn('milo-management-api')}:live`,
      version: '5',
      sourceCommit: revision,
      codeSha256: `${'Z'.repeat(42)}w=`,
    },
    images: Object.fromEntries(
      ['worker', 'runtime'].map((component) => [
        component,
        {
          repositoryUri: `${account}.dkr.ecr.${region}.amazonaws.com/milo/${component}`,
          sourceCommit: revision,
          manifestDigest: `sha256:${'d'.repeat(64)}`,
          imageId: `sha256:${'e'.repeat(64)}`,
          platform: 'linux/arm64',
        },
      ])
    ),
    model: {
      id: 'global.openai.gpt-6.1-sol',
      inferenceProfileArn: `arn:aws:bedrock:${region}:${account}:inference-profile/global.openai.gpt-6.1-sol`,
      foundationModelArns: ['arn:aws:bedrock:::foundation-model/openai.gpt-6.1-sol'],
      projectArn: `arn:aws:bedrock:${region}:${account}:project/default`,
    },
    retainedData: [
      {
        stack: 'MiloFoundation',
        logicalId: 'Store',
        disposition: 'existing-retained',
        physicalId: 'existing-table',
      },
    ],
    observability: { spaceName: 'milo' },
  }
  const codeRole = `arn:aws:iam::${account}:role/milo-code`
  const evidence = {
    repositories: {},
    images: {},
    imageTags: {},
    apiUrl: {
      FunctionUrl: `https://abcdefghijklmnopqrstuvwxyz012345.lambda-url.${region}.on.aws/`,
      FunctionArn: expected.api.aliasArn,
      AuthType: 'AWS_IAM',
      InvokeMode: 'RESPONSE_STREAM',
    },
    distribution: {
      DistributionConfig: {
        WebACLId: expected.ingress.webAclArn,
        Origins: {
          Quantity: 2,
          Items: [
            { Id: 'web', DomainName: 'milo-web.s3.amazonaws.com', OriginAccessControlId: 'WEBOAC' },
            {
              Id: 'api',
              DomainName: `abcdefghijklmnopqrstuvwxyz012345.lambda-url.${region}.on.aws`,
              OriginPath: '',
              OriginAccessControlId: 'APIOAC',
              CustomOriginConfig: { OriginProtocolPolicy: 'https-only', OriginReadTimeout: 120 },
            },
          ],
        },
        CacheBehaviors: {
          Quantity: 2,
          Items: ['/api', '/api/*'].map((PathPattern) => ({
            PathPattern,
            TargetOriginId: 'api',
            LambdaFunctionAssociations: { Quantity: 0 },
          })),
        },
      },
    },
    apiOriginAccess: {
      OriginAccessControl: {
        Id: 'APIOAC',
        OriginAccessControlConfig: {
          OriginAccessControlOriginType: 'lambda',
          SigningBehavior: 'always',
          SigningProtocol: 'sigv4',
        },
      },
    },
    apiLambdaPolicy: {
      Policy: {
        Statement: [
          ['lambda:InvokeFunctionUrl', { StringEquals: { 'lambda:FunctionUrlAuthType': 'AWS_IAM' } }],
          ['lambda:InvokeFunction', { Bool: { 'lambda:InvokedViaFunctionUrl': 'true' } }],
        ].map(([Action, condition]) => ({
          Effect: 'Allow',
          Principal: { Service: 'cloudfront.amazonaws.com' },
          Action,
          Resource: expected.api.aliasArn,
          Condition: {
            ArnLike: { 'AWS:SourceArn': `arn:aws:cloudfront::${account}:distribution/E1TESTDISTRIBUTION` },
            ...condition,
          },
        })),
      },
    },
    apiAlias: { AliasArn: expected.api.aliasArn, FunctionVersion: '5' },
    apiFunction: {
      Configuration: {
        Version: '5',
        State: 'Active',
        LastUpdateStatus: 'Successful',
        PackageType: 'Zip',
        Runtime: 'provided.al2023',
        Architectures: ['arm64'],
        CodeSha256: expected.api.codeSha256,
        Environment: {
          Variables: { MILO_REVISION: revision, MILO_CONFIGURATION_REVISION: configurationRevision },
        },
      },
    },
    waf: {
      WebACL: {
        ARN: expected.ingress.webAclArn,
        Rules: [
          { OverrideAction: { None: {} }, Statement: { ManagedRuleGroupStatement: { VendorName: 'AWS' } } },
        ],
      },
    },
    stateMachine: {
      stateMachineArn: stateMachine.arn,
      type: 'STANDARD',
      status: 'ACTIVE',
      roleArn: stateMachine.roleArn,
      definition: JSON.stringify({
        StartAt: 'Step',
        States: { Step: { Type: 'Task', Parameters: { FunctionName: conductorStep.aliasArn } } },
      }),
    },
    schedule: {
      Name: schedule.name,
      GroupName: schedule.group,
      State: 'ENABLED',
      ScheduleExpression: 'rate(1 minute)',
      Target: {
        Arn: dispatcher.aliasArn,
        RoleArn: schedule.roleArn,
        Input: JSON.stringify({ scheduledAt: '<aws.scheduler.scheduled-time>' }),
      },
    },
    announcementRule: {
      Name: announcementRule.name,
      State: 'ENABLED',
      EventBusName: 'default',
      EventPattern: JSON.stringify({
        source: ['milo.control'],
        'detail-type': ['Milo state changed'],
        detail: { namespace: ['milo'] },
      }),
    },
    announcementTargets: {
      Targets: [
        {
          Id: 'Dispatch',
          Arn: conductorStep.aliasArn,
          RetryPolicy: { MaximumRetryAttempts: 2, MaximumEventAgeInSeconds: 60 },
        },
      ],
    },
    dispatcherRuleNames: { RuleNames: [] },
    conductorEndTargets: {
      Targets: [
        {
          Id: 'Record',
          Arn: conductorStep.aliasArn,
          RetryPolicy: { MaximumRetryAttempts: 2, MaximumEventAgeInSeconds: 60 },
        },
      ],
    },
    conductorStepRuleNames: { RuleNames: [announcementRule.name, conductorEndRule] },
    defaultBusRules: {
      Rules: [
        {
          Name: announcementRule.name,
          State: 'ENABLED',
          EventBusName: 'default',
          EventPattern: JSON.stringify({
            source: ['milo.control'],
            'detail-type': ['Milo state changed'],
            detail: { namespace: ['milo'] },
          }),
        },
        {
          Name: conductorEndRule,
          State: 'ENABLED',
          EventBusName: 'default',
          EventPattern: JSON.stringify({
            source: ['aws.states'],
            'detail-type': ['Step Functions Execution Status Change'],
            detail: {
              status: ['SUCCEEDED', 'FAILED', 'TIMED_OUT', 'ABORTED'],
              stateMachineArn: [stateMachine.arn],
            },
          }),
        },
        {
          Name: 'someone-elses-rule',
          State: 'ENABLED',
          EventBusName: 'default',
          EventPattern: '{"source":["aws.ec2"]}',
        },
      ],
    },
    roles: {
      controlSteps: {
        roleArn: controlRole,
        attachedManagedPolicies: [],
        inlinePolicies: [
          {
            Statement: [
              {
                Effect: 'Allow',
                Action: ['dynamodb:GetItem', 'dynamodb:Query', 'dynamodb:UpdateItem'],
                Resource: `arn:aws:dynamodb:${region}:${account}:table/milo-canonical`,
              },
              {
                Effect: 'Allow',
                Action: ['bedrock-agentcore:InvokeAgentRuntime', 'bedrock-agentcore:StopRuntimeSession'],
                Resource: [runtime.arn, `${runtime.arn}/runtime-endpoint/DEFAULT`],
              },
              {
                Effect: 'Allow',
                Action: 'ssm:GetParameter',
                Resource: `arn:aws:ssm:${region}:${account}:parameter/milo/runtime/code-arn`,
              },
            ],
          },
        ],
      },
      conductorMachine: {
        roleArn: stateMachine.roleArn,
        attachedManagedPolicies: [],
        inlinePolicies: [
          {
            Statement: [
              { Effect: 'Allow', Action: 'lambda:InvokeFunction', Resource: conductorStep.aliasArn },
            ],
          },
        ],
      },
      dispatchSchedule: {
        roleArn: schedule.roleArn,
        attachedManagedPolicies: [],
        inlinePolicies: [
          {
            Statement: [{ Effect: 'Allow', Action: 'lambda:InvokeFunction', Resource: dispatcher.aliasArn }],
          },
        ],
      },
      codeRuntime: {
        roleArn: codeRole,
        attachedManagedPolicies: [],
        inlinePolicies: [
          {
            Statement: [
              {
                Effect: 'Allow',
                Action: ['bedrock:InvokeModel', 'bedrock:InvokeModelWithResponseStream'],
                Resource: [
                  expected.model.inferenceProfileArn,
                  ...expected.model.foundationModelArns,
                  expected.model.projectArn,
                ],
              },
              {
                Effect: 'Allow',
                Action: 'bedrock:GetInferenceProfile',
                Resource: expected.model.inferenceProfileArn,
              },
            ],
          },
        ],
      },
    },
    data: [
      {
        stack: 'MiloFoundation',
        logicalId: 'Store',
        before: { physicalId: 'existing-table' },
        after: { physicalId: 'existing-table', retention: 'Retain' },
      },
    ],
    traceSegmentDestination: { Destination: 'CloudWatchLogs', Status: 'ACTIVE' },
    spansLogGroup: {
      logGroups: [
        {
          logGroupName: 'aws/spans',
          retentionInDays: 90,
          arn: `arn:aws:logs:${region}:${account}:log-group:aws/spans:*`,
        },
      ],
    },
    omniSpaces: {
      spaces: [
        { name: 'milo', arn: `arn:aws:cloudwatchomni:${region}:${account}:space/milo`, status: 'ACTIVE' },
      ],
    },
  }
  for (const component of ['worker', 'runtime']) {
    const image = expected.images[component]
    evidence.repositories[component] = {
      repositories: [{ repositoryUri: image.repositoryUri, imageTagMutability: 'IMMUTABLE' }],
    }
    evidence.images[component] = {
      images: [
        {
          imageId: { imageDigest: image.manifestDigest },
          imageManifest: JSON.stringify({ schemaVersion: 2, config: { digest: image.imageId } }),
        },
      ],
    }
    evidence.imageTags[component] = {
      imageDetails: [{ imageDigest: image.manifestDigest, imageTags: [revision] }],
    }
  }
  for (const [step, target, command] of [
    ['dispatcher', dispatcher, '/opt/milo/bin/dispatcher'],
    ['conductorStep', conductorStep, '/opt/milo/bin/conductor-step'],
  ]) {
    evidence[`${step}Alias`] = { AliasArn: target.aliasArn, FunctionVersion: target.version }
    evidence[`${step}Function`] = {
      Configuration: {
        Role: controlRole,
        Version: target.version,
        State: 'Active',
        LastUpdateStatus: 'Successful',
        PackageType: 'Image',
        Architectures: ['arm64'],
        ImageConfigResponse: { ImageConfig: { Command: [command], WorkingDirectory: '/var/task' } },
        Environment: {
          Variables: {
            MILO_REVISION: revision,
            MILO_CONFIGURATION_REVISION: configurationRevision,
            MILO_CONDUCTOR_STATE_MACHINE_ARN: stateMachine.arn,
          },
        },
        TracingConfig: { Mode: 'PassThrough' },
      },
      Code: {
        ResolvedImageUri: `${expected.images.worker.repositoryUri}@${expected.images.worker.manifestDigest}`,
      },
      ...(step === 'dispatcher' ? { Concurrency: { ReservedConcurrentExecutions: 1 } } : {}),
    }
  }
  for (const component of ['runtime']) {
    const target = expected[component]
    evidence[`${component}Endpoint`] = {
      status: 'READY',
      agentRuntimeArn: target.arn,
      name: 'DEFAULT',
      liveVersion: target.version,
    }
    evidence[`${component}Runtime`] = {
      status: 'READY',
      platformVersion: 'V2',
      agentRuntimeArn: target.arn,
      agentRuntimeVersion: target.version,
      roleArn: codeRole,
      agentRuntimeArtifact: {
        containerConfiguration: { containerUri: `${expected.images[component].repositoryUri}:${revision}` },
      },
      environmentVariables: {
        MILO_REVISION: revision,
        MILO_MODEL: expected.model.id,
        MILO_MODEL_PROVIDER: 'bedrock-runtime',
      },
    }
  }
  return { expected, evidence }
}

test('read-only evidence checks bind image digests, aliases, IAM, readiness and retained identities', () => {
  const { expected, evidence } = releaseFixture()
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  const cases = [
    (value) => {
      value.imageTags.worker.imageDetails[0].imageDigest = `sha256:${'f'.repeat(64)}`
    },
    (value) => {
      value.runtimeEndpoint.status = 'UPDATING'
    },
    (value) => {
      value.dispatcherFunction.Concurrency.ReservedConcurrentExecutions = 2
    },
    (value) => {
      value.conductorStepFunction.Code.ResolvedImageUri = `${expected.images.runtime.repositoryUri}@${expected.images.runtime.manifestDigest}`
    },
    (value) => {
      value.dispatcherFunction.Configuration.PackageType = 'Zip'
    },
    // Each control step runs its own command of the control image, with nothing in front of it.
    (value) => {
      value.dispatcherFunction.Configuration.ImageConfigResponse.ImageConfig.Command = [
        '/opt/milo/bin/conductor-step',
      ]
    },
    (value) => {
      value.conductorStepFunction.Configuration.ImageConfigResponse.ImageConfig.Command = [
        '/opt/milo/bin/runtime',
      ]
    },
    (value) => {
      value.conductorStepFunction.Configuration.ImageConfigResponse.ImageConfig.EntryPoint = ['/bin/sh']
    },
    (value) => {
      delete value.dispatcherFunction.Configuration.ImageConfigResponse
    },
    (value) => {
      value.imageTags.runtime.imageDetails[0].imageDigest = `sha256:${'f'.repeat(64)}`
    },
    (value) => {
      delete value.dispatcherFunction.Configuration.Environment.Variables.MILO_CONDUCTOR_STATE_MACHINE_ARN
    },
    (value) => {
      value.conductorStepAlias.FunctionVersion = '5'
    },
    (value) => {
      value.dispatcherFunction.Configuration.Environment.Variables.MILO_REVISION = configurationRevision
    },
    (value) => {
      value.stateMachine.definition = JSON.stringify({
        States: { Step: { Parameters: { FunctionName: value.dispatcherAlias.AliasArn } } },
      })
    },
    (value) => {
      value.schedule.State = 'DISABLED'
    },
    (value) => {
      // A schedule of the same name in another group is not the one the alarms watch.
      value.schedule.GroupName = 'default'
    },
    (value) => {
      // The Code Runtime carries no configuration revision, so an infrastructure release leaves it alone.
      value.runtimeRuntime.environmentVariables.MILO_CONFIGURATION_REVISION = revision
    },
    (value) => {
      value.apiAlias.FunctionVersion = '$LATEST'
    },
    (value) => {
      value.apiUrl.AuthType = 'NONE'
    },
    (value) => {
      value.apiUrl.InvokeMode = 'BUFFERED'
    },
    (value) => {
      // A URL of the function's other versions, not of the live alias.
      value.apiUrl.FunctionArn = value.apiUrl.FunctionArn.replace(/:live$/, '')
    },
    (value) => {
      value.apiLambdaPolicy.Policy.Statement.pop()
    },
    (value) => {
      value.apiLambdaPolicy.Policy.Statement[0].Resource = '*'
    },
    (value) => {
      value.roles.conductorMachine.inlinePolicies[0].Statement[0].Action = [
        'lambda:InvokeFunction',
        'states:StartExecution',
      ]
    },
    (value) => {
      value.roles.dispatchSchedule.inlinePolicies[0].Statement[0].Resource = '*'
    },
    (value) => {
      value.roles.controlSteps.inlinePolicies[0].Statement[1].Resource = '*'
    },
    (value) => {
      value.roles.controlSteps.inlinePolicies[0].Statement[2].Resource = '*'
    },
    (value) => {
      value.roles.controlSteps.inlinePolicies[0].Statement[0].Action = 'bedrock-agentcore:*'
    },
    (value) => {
      value.conductorStepFunction.Configuration.Role = value.roles.conductorMachine.roleArn
    },
    (value) => {
      value.announcementRule.EventPattern = JSON.stringify({ source: ['milo.control'] })
    },
    // A rule without the namespace serves every installation's announcements in the account and Region.
    (value) => {
      value.announcementRule.EventPattern = JSON.stringify({
        source: ['milo.control'],
        'detail-type': ['Milo state changed'],
      })
    },
    // A rule for another installation's namespace never serves this one's.
    (value) => {
      value.announcementRule.EventPattern = JSON.stringify({
        source: ['milo.control'],
        'detail-type': ['Milo state changed'],
        detail: { namespace: ['other'] },
      })
    },
    (value) => {
      value.announcementTargets.Targets.push({ Id: 'Other', Arn: value.conductorStepAlias.AliasArn })
    },
    (value) => {
      value.roles.codeRuntime.inlinePolicies[0].Statement[0].Action = 's3:ListBucket'
    },
    (value) => {
      value.roles.codeRuntime.inlinePolicies[0].Statement[0].Resource = '*'
    },
    (value) => {
      value.data[0].after.physicalId = 'replacement-table'
    },
    // The API's live version must hold exactly the zip its commit built, as an arm64 zip on the OS-only runtime.
    (value) => {
      value.apiFunction.Configuration.CodeSha256 = `${'Y'.repeat(42)}w=`
    },
    (value) => {
      value.apiFunction.Configuration.PackageType = 'Image'
    },
    (value) => {
      value.apiFunction.Configuration.Runtime = 'nodejs26.x'
    },
    (value) => {
      value.apiFunction.Configuration.Architectures = ['x86_64']
    },
    (value) => {
      value.apiAlias.FunctionVersion = '4'
    },
    (value) => {
      value.apiFunction.Configuration.Environment.Variables.MILO_REVISION = configurationRevision
    },
    // An `/api` path that reaches another origin, an unsigned or path-prefixed origin, an edge function, a
    // distribution without the web ACL, or an invocation grant to anyone but this distribution is refused.
    (value) => {
      value.distribution.DistributionConfig.CacheBehaviors.Items[1].TargetOriginId = 'web'
    },
    (value) => {
      value.distribution.DistributionConfig.CacheBehaviors.Items.shift()
    },
    (value) => {
      value.distribution.DistributionConfig.CacheBehaviors.Items[0].LambdaFunctionAssociations = {
        Quantity: 1,
      }
    },
    (value) => {
      delete value.distribution.DistributionConfig.Origins.Items[1].OriginAccessControlId
    },
    (value) => {
      value.distribution.DistributionConfig.Origins.Items[1].OriginPath = '/live'
    },
    (value) => {
      value.distribution.DistributionConfig.WebACLId = ''
    },
    (value) => {
      value.apiOriginAccess.OriginAccessControl.OriginAccessControlConfig.SigningBehavior = 'no-override'
    },
    (value) => {
      value.apiOriginAccess.OriginAccessControl.Id = 'OTHER'
    },
    (value) => {
      value.apiLambdaPolicy.Policy.Statement[0].Condition.ArnLike['AWS:SourceArn'] = '*'
    },
    (value) => {
      value.apiLambdaPolicy.Policy.Statement[1].Principal = { Service: 'apigateway.amazonaws.com' }
    },
    (value) => {
      delete value.apiLambdaPolicy.Policy.Statement[1].Condition.Bool
    },
    (value) => {
      value.apiLambdaPolicy.Policy.Statement.push({ ...value.apiLambdaPolicy.Policy.Statement[0] })
    },
    (value) => {
      value.waf.WebACL.ARN = value.waf.WebACL.ARN.replace('milo-cloudfront', 'other')
    },
  ]
  for (const change of cases) {
    const changed = structuredClone(evidence)
    change(changed)
    assert.throws(() => verifyRelease(expected, changed))
  }
  // A release whose API zip is not pinned is not accepted, nor one without the control image.
  const { api: _api, ...unpinned } = expected
  assert.throws(() => verifyRelease(unpinned, evidence), /API zip evidence missing/)
  const { worker: _worker, ...images } = expected.images
  assert.throws(
    () => verifyRelease({ ...expected, images }, evidence),
    /Immutable image evidence missing: worker/
  )
})

test('release acceptance rejects V1 or missing platform evidence even when endpoint and image are ready', () => {
  for (const component of ['runtime']) {
    for (const platformVersion of ['V1', undefined]) {
      const { expected, evidence } = releaseFixture()
      evidence[`${component}Runtime`].platformVersion = platformVersion
      assert.throws(() => verifyRelease(expected, evidence), /Runtime platform must be V2/)
    }
  }
})

test('binds containerd manifest image IDs and classic configuration IDs to the same published content', () => {
  const { expected, evidence } = releaseFixture()
  expected.images.runtime.imageId = expected.images.runtime.manifestDigest
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  expected.images.runtime.imageId = `sha256:${'f'.repeat(64)}`
  assert.throws(() => verifyRelease(expected, evidence), /Published image differs/)
})

test('release acceptance requires the conductor-end rule to invoke the conductor step on the conductor machine’s execution ends only', () => {
  const { expected, evidence } = releaseFixture()
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  const conductorEnd = (value) =>
    value.defaultBusRules.Rules.find((rule) => rule.Name.includes('ConductorEnd'))
  const pattern = (value) => JSON.parse(conductorEnd(value).EventPattern)
  const repattern = (value, change) => {
    const next = pattern(value)
    change(next)
    conductorEnd(value).EventPattern = JSON.stringify(next)
  }
  const missing = [
    (value) => {
      delete value.conductorStepRuleNames
    },
    (value) => {
      delete value.defaultBusRules
    },
    (value) => {
      value.conductorStepRuleNames.RuleNames = [expected.announcementRule.name]
    },
    (value) => {
      value.defaultBusRules.Rules = value.defaultBusRules.Rules.filter(
        (rule) => !rule.Name.includes('ConductorEnd')
      )
    },
  ]
  for (const change of missing) {
    const changed = structuredClone(evidence)
    change(changed)
    assert.throws(
      () => verifyRelease(expected, changed),
      /conductor-end rule|rules that invoke the conductor step/
    )
  }
  const wrong = [
    (value) => {
      conductorEnd(value).State = 'DISABLED'
    },
    (value) => {
      conductorEnd(value).EventBusName = 'another-bus'
    },
    (value) =>
      repattern(value, (next) => {
        next.detail.stateMachineArn = [expected.stateMachine.arn.replace('milo-conductor', 'another')]
      }),
    (value) =>
      repattern(value, (next) => {
        next.source = ['milo.control']
      }),
    (value) =>
      repattern(value, (next) => {
        next['detail-type'] = ['Step Functions State Machine Status Change']
      }),
    (value) =>
      repattern(value, (next) => {
        next.detail.status = ['FAILED']
      }),
    (value) =>
      repattern(value, (next) => {
        delete next.detail.stateMachineArn
      }),
    (value) =>
      repattern(value, (next) => {
        next.account = [account]
      }),
    (value) => {
      // A third rule invokes the conductor step as well.
      value.conductorStepRuleNames.RuleNames.push('someone-elses-rule')
    },
    (value) => {
      // The announcement rule is not among the rules that invoke the conductor step.
      value.conductorStepRuleNames.RuleNames = value.conductorStepRuleNames.RuleNames.filter(
        (name) => name !== expected.announcementRule.name
      )
    },
  ]
  for (const change of wrong) {
    const changed = structuredClone(evidence)
    change(changed)
    assert.throws(() => verifyRelease(expected, changed))
  }
})

test('release acceptance requires notifications to run their tick through the conductor step and nothing else to start the dispatcher', () => {
  const { expected, evidence } = releaseFixture()
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  for (const targets of ['announcementTargets', 'conductorEndTargets']) {
    const target = (value) => value[targets].Targets[0]
    const changes = [
      (value) => {
        delete value[targets]
      },
      (value) => {
        value[targets].Targets = []
      },
      (value) => {
        // The dispatcher's one pass at a time would hold the notification back.
        target(value).Arn = expected.dispatcher.aliasArn
      },
      (value) => {
        target(value).Arn = expected.api.aliasArn
      },
      (value) => {
        delete target(value).RetryPolicy
      },
      (value) => {
        target(value).RetryPolicy.MaximumRetryAttempts = 185
      },
      (value) => {
        target(value).RetryPolicy.MaximumEventAgeInSeconds = 86400
      },
      (value) => {
        value[targets].Targets.push({
          Id: 'Other',
          Arn: expected.dispatcher.aliasArn,
          RetryPolicy: { MaximumRetryAttempts: 0 },
        })
      },
    ]
    for (const change of changes) {
      const changed = structuredClone(evidence)
      change(changed)
      assert.throws(() => verifyRelease(expected, changed), /through the conductor step alias only/, targets)
    }
  }
  // Only the schedule starts the dispatcher.
  for (const names of [
    undefined,
    ['MiloPlatform-DispatchOnConductorEnd-test'],
    [expected.announcementRule.name],
  ]) {
    const changed = structuredClone(evidence)
    if (names === undefined) delete changed.dispatcherRuleNames
    else changed.dispatcherRuleNames.RuleNames = names
    assert.throws(() => verifyRelease(expected, changed), /only its schedule does/)
  }
  // A rule other than the conductor-end rule invoking the conductor step is refused.
  const changed = structuredClone(evidence)
  changed.conductorStepRuleNames.RuleNames = [
    expected.announcementRule.name,
    'MiloPlatform-SomethingElse-test',
  ]
  assert.throws(() => verifyRelease(expected, changed), /conductor-end rule is not observed/)
  // The release expectation names no conductor-end rule: the rules invoking the conductor step name it.
  assert.equal('conductorEndRule' in expected, false)
})

test('release acceptance requires the dispatcher schedule to pass each pass the instant it was scheduled for', () => {
  const { expected, evidence } = releaseFixture()
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  for (const input of [
    undefined,
    '{}',
    'not json',
    JSON.stringify({ scheduledAt: '2026-11-26T07:16:00Z' }),
    JSON.stringify({ scheduledAt: '<aws.scheduler.execution-id>' }),
    JSON.stringify({ scheduledAt: '<aws.scheduler.scheduled-time>', actorId: 'admin' }),
  ]) {
    const changed = structuredClone(evidence)
    if (input === undefined) delete changed.schedule.Target.Input
    else changed.schedule.Target.Input = input
    assert.throws(() => verifyRelease(expected, changed), /instant it was scheduled for/)
  }
})

test('operator output contains read-only command arguments, never deploy/publication calls', () => {
  const { expected, evidence } = releaseFixture()
  const commands = operatorCommands(expected)
  assert.ok(commands.length > 15)
  // The API's alias, the version it names, that alias's invocation policy and its Function URL.
  assert.deepEqual(
    commands
      .filter((command) => command.argv[3] === 'lambda' && command.file.startsWith('api'))
      .map((command) => command.argv.slice(3, 9)),
    [
      [
        'lambda',
        'get-alias',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-management-api`,
        '--name',
        'live',
      ],
      [
        'lambda',
        'get-function',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-management-api`,
        '--qualifier',
        '5',
      ],
      [
        'lambda',
        'get-policy',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-management-api`,
        '--qualifier',
        'live',
      ],
      [
        'lambda',
        'get-function-url-config',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-management-api`,
        '--qualifier',
        'live',
      ],
    ]
  )
  for (const command of commands) {
    assert.equal(command.argv[0], 'aws')
    assert.match(command.argv[4], /^(get-|describe-|list-|batch-get-image)/)
  }
  const observability = commands
    .filter((command) => ['xray', 'logs', 'cloudwatchomni'].includes(command.argv[3]))
    .map((command) => [command.file, command.argv.slice(1, 5).join(' ')])
  assert.deepEqual(observability, [
    ['traceSegmentDestination.json', `--region ${expected.region} xray get-trace-segment-destination`],
    ['spansLogGroup.json', `--region ${expected.region} logs describe-log-groups`],
    ['omniSpaces.json', `--region ${expected.region} cloudwatchomni list-spaces`],
  ])
  // The distribution and its web ACL are read from CloudFront's global API in us-east-1, and the API origin's
  // access control by the ID the distribution and the alias URL answer.
  const ingress = (listed) =>
    listed
      .filter((command) => ['cloudfront', 'wafv2'].includes(command.argv[3]))
      .map((command) => [command.file, command.argv.slice(1, -2).join(' ')])
  const global = [
    ['distribution.json', '--region us-east-1 cloudfront get-distribution-config --id E1TESTDISTRIBUTION'],
    [
      'waf.json',
      '--region us-east-1 wafv2 get-web-acl --scope CLOUDFRONT --name milo-cloudfront --id 0123abcd-test',
    ],
  ]
  assert.deepEqual(ingress(commands), global)
  assert.deepEqual(
    ingress(operatorCommands(expected, { distribution: evidence.distribution, apiUrl: evidence.apiUrl })),
    [
      global[0],
      ['apiOriginAccess.json', '--region us-east-1 cloudfront get-origin-access-control --id APIOAC'],
      global[1],
    ]
  )
  // The rules naming the dispatcher (none may) and the conductor step are read from their aliases, and the
  // default bus's rules, with no rule name given.
  const events = (listed) =>
    listed
      .filter((command) => command.argv[3] === 'events')
      .map((command) => [command.file, command.argv.slice(4, -2)])
  const rules = [
    ['announcementRule.json', ['describe-rule', '--name', expected.announcementRule.name]],
    ['announcementTargets.json', ['list-targets-by-rule', '--rule', expected.announcementRule.name]],
    ['dispatcherRuleNames.json', ['list-rule-names-by-target', '--target-arn', expected.dispatcher.aliasArn]],
    ['defaultBusRules.json', ['list-rules', '--event-bus-name', 'default']],
    [
      'conductorStepRuleNames.json',
      ['list-rule-names-by-target', '--target-arn', expected.conductorStep.aliasArn],
    ],
  ]
  assert.deepEqual(events(commands), rules)
  // Once those answers are supplied, the conductor-end rule's targets are read by the name they give it.
  const observed = { conductorStepRuleNames: evidence.conductorStepRuleNames }
  assert.deepEqual(events(operatorCommands(expected, observed)), [
    ...rules.slice(0, 4),
    [
      'conductorEndTargets.json',
      ['list-targets-by-rule', '--rule', 'MiloPlatform-DispatchOnConductorEnd-test'],
    ],
    ...rules.slice(4),
  ])
  // An answer that names no other rule, or more than one, gives no name to read.
  for (const names of [
    [expected.announcementRule.name],
    [expected.announcementRule.name, 'MiloPlatform-DispatchOnConductorEnd-test', 'someone-elses-rule'],
  ])
    assert.deepEqual(
      events(operatorCommands(expected, { conductorStepRuleNames: { RuleNames: names } })),
      rules
    )
})

test('release acceptance requires active Transaction Search, 90-day spans and the Omni space, and no Lambda tracing', () => {
  const { expected, evidence } = releaseFixture()
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  // Milo's spans travel over OTLP: whether a Lambda also writes invocation segments is not a release condition.
  const untraced = structuredClone(evidence)
  delete untraced.dispatcherFunction.Configuration.TracingConfig
  untraced.conductorStepFunction.Configuration.TracingConfig = { Mode: 'Active' }
  assert.equal(verifyRelease(expected, untraced).awsCallsPerformed, false)
  // A shared spans group another system created keeps its own shorter retention.
  const shared = structuredClone(evidence)
  shared.spansLogGroup.logGroups[0].retentionInDays = 30
  assert.equal(verifyRelease(expected, shared).awsCallsPerformed, false)
  // Other response shapes of the space listing are read too.
  const listed = structuredClone(evidence)
  listed.omniSpaces = { Spaces: [{ spaceName: 'milo', spaceArn: evidence.omniSpaces.spaces[0].arn }] }
  assert.equal(verifyRelease(expected, listed).awsCallsPerformed, false)
  const cases = [
    [(value) => (value.traceSegmentDestination.Destination = 'XRay'), /Transaction Search is not active/],
    [(value) => (value.traceSegmentDestination.Status = 'PENDING'), /Transaction Search is not active/],
    [(value) => delete value.traceSegmentDestination, /Transaction Search is not active/],
    [(value) => (value.spansLogGroup.logGroups[0].retentionInDays = 180), /1 to 90 days/],
    [(value) => delete value.spansLogGroup.logGroups[0].retentionInDays, /1 to 90 days/],
    [(value) => (value.spansLogGroup.logGroups = []), /1 to 90 days/],
    [(value) => (value.omniSpaces.spaces = []), /Omni space is missing/],
    [(value) => delete value.omniSpaces, /Omni space is missing/],
    [(value) => (value.omniSpaces.spaces[0].name = 'other'), /Omni space is missing/],
    [
      (value) =>
        (value.omniSpaces.spaces[0].arn = 'arn:aws:cloudwatchomni:us-west-2:123456789012:space/milo'),
      /not in the operating Region/,
    ],
    [(value) => (value.omniSpaces.spaces[0].status = 'DELETING'), /not active/],
  ]
  for (const [change, message] of cases) {
    const changed = structuredClone(evidence)
    change(changed)
    assert.throws(() => verifyRelease(expected, changed), message)
  }
  const unnamed = structuredClone(expected)
  delete unnamed.observability
  assert.throws(() => verifyRelease(unnamed, evidence), /Omni space name is required/)
})

test('a release whose records the deployed one refuses is named before anything is deployed', async () => {
  const { recordBreaks } = await import('./release-plan.mjs')
  const revision = 'b'.repeat(40)
  const deployed = { worker: 'a'.repeat(40), api: 'a'.repeat(40) }
  const path = 'contracts/store/definitions/Item.json'
  const schema = (fields, required) => ({
    type: 'object',
    properties: { items: { type: 'array', items: { type: 'object', properties: fields, required } } },
    required: ['items'],
  })
  const text = { type: 'string' }
  const breaks = (previous, next, paths = [path]) =>
    recordBreaks({
      revision,
      deployed,
      changed: () => paths,
      show: (commit) => JSON.stringify(commit === revision ? next : previous),
    })
  const before = schema({ id: text }, ['id'])
  const optional = schema({ id: text, note: text }, ['id'])
  const required = schema({ id: text, note: text }, ['id', 'note'])
  assert.deepEqual(breaks(before, optional), [])
  assert.deepEqual(breaks(optional, required), [])
  assert.match(breaks(before, required).join(), /Item\.json.*note/)
  assert.match(breaks(required, before).join(), /Item\.json.*note/)
  assert.deepEqual(breaks(optional, before), [])
  // A record kind of its own has no earlier records, and other files are not records.
  assert.deepEqual(breaks(null, required), [])
  assert.deepEqual(breaks(before, required, ['contracts/runtime/hookResult.json']), [])
})

test('a release rebuilds only components whose inputs changed and leaves the others deployed', async () => {
  const { releasePlan } = await import('./release-plan.mjs')
  const revision = 'b'.repeat(40),
    deployed = {
      worker: 'a'.repeat(40),
      runtime: 'a'.repeat(40),
      api: 'a'.repeat(40),
      'deploy-steps': 'a'.repeat(40),
      configuration: 'c'.repeat(40),
    }
  const zips = ['api', 'deploy-steps']
  const zipCommits = ['ApiSourceCommit', 'DeployStepsSourceCommit']
  const plan = (paths) => releasePlan({ revision, deployed, changed: () => paths })
  // A change of the documents alone updates no image, no zip and no stack parameter.
  assert.deepEqual(plan(['SPEC.md']), {
    revision,
    images: [],
    zips: [],
    parameters: {
      WorkerSourceCommit: deployed.worker,
      RuntimeSourceCommit: deployed.runtime,
      ApiSourceCommit: deployed['api'],
      DeployStepsSourceCommit: deployed['deploy-steps'],
      ConfigurationSourceCommit: deployed.configuration,
    },
    stack: false,
  })
  // No image or zip is built from the TypeScript packages, or the workspace manifests.
  for (const path of [
    'packages/core/src/model.ts',
    'packages/runner/src/remote-contract.ts',
    'package.json',
    'bun.lock',
  ]) {
    const untouched = plan([path])
    assert.deepEqual([path, untouched.images, untouched.zips, untouched.stack], [path, [], [], false])
  }
  // A server change rebuilds the control image, the Code Runtime and every zip, and moves their commits.
  for (const path of [
    'server/crates/rt-runner/src/runner.rs',
    'server/crates/dispatcher/src/main.rs',
    'server/crates/conductor-step/Cargo.toml',
    'server/Cargo.toml',
    'server/Cargo.lock',
    'server/rust-toolchain.toml',
    'server/crates/cstore/schema/definitions/Analysis.json',
    'server/crates/tz/data/zones.json',
    'server/crates/table/src/lib.rs',
  ]) {
    const server = plan([path])
    assert.deepEqual([path, server.images, server.zips], [path, ['worker', 'runtime'], zips])
    assert.equal(server.parameters.RuntimeSourceCommit, revision)
    assert.equal(server.parameters.WorkerSourceCommit, revision)
    for (const name of zipCommits) assert.equal(server.parameters[name], revision, name)
    assert.equal(server.stack, true)
  }
  // The zips and the images hold the server's sources only: a test, a fixture or a check leaves them alone.
  for (const path of [
    'server/crates/store/tests/it/main.rs',
    'server/crates/store/testdata/codec.json',
    'server/crates/rt-verify/src/checks_tests.rs',
    'server/crates/domain/clippy.toml',
    'server/crates/architecture/src/lib.rs',
  ]) {
    assert.deepEqual(plan([path]).zips, [], path)
    assert.deepEqual(plan([path]).images, [], path)
  }
  // The one build every zip and image takes its executables from rebuilds them all.
  assert.deepEqual(
    [plan(['scripts/cloud/build-server.mjs']).images, plan(['scripts/cloud/build-server.mjs']).zips],
    [['worker', 'runtime'], zips]
  )
  // The control image's Dockerfile rebuilds the control image alone.
  assert.deepEqual(
    [plan(['server/Control.Dockerfile']).images, plan(['server/Control.Dockerfile']).zips],
    [['worker'], []]
  )
  // The Code Runtime's own inputs rebuild the Code Runtime alone.
  for (const path of [
    'packages/runner/AgentCore.Dockerfile',
    'packages/runner/assets/ontology-check.mjs',
    'tools.lock.json',
  ]) {
    assert.deepEqual([path, plan([path]).images, plan([path]).zips], [path, ['runtime'], []])
  }
  // The zip build and the context verification it runs from rebuild the zips, and no image.
  for (const path of ['scripts/cloud/build-zip.mjs', 'scripts/cloud/context.mjs']) {
    assert.deepEqual(plan([path]).zips, zips, path)
    for (const name of zipCommits) assert.equal(plan([path]).parameters[name], revision, name)
  }
  assert.deepEqual(plan(['scripts/cloud/build-zip.mjs']).images, [])
  // An infra change moves the configuration only.
  const infra = plan(['packages/infra/src/compute.ts'])
  assert.deepEqual(infra.images, [])
  assert.deepEqual(infra.zips, [])
  assert.equal(infra.parameters.ConfigurationSourceCommit, revision)
  assert.equal(infra.stack, true)
  // A deployed commit unknown to this checkout is rebuilt, and so is a component never deployed before.
  const unknown = releasePlan({ revision, deployed, changed: () => null })
  assert.deepEqual([unknown.images, unknown.zips], [['worker', 'runtime'], zips])
  const { api: _never, ...before } = deployed
  const first = releasePlan({ revision, deployed: before, changed: () => ['SPEC.md'] })
  assert.deepEqual(
    [first.images, first.zips, first.parameters.ApiSourceCommit, first.parameters.WorkerSourceCommit],
    [[], ['api'], revision, deployed.worker]
  )
})

test('every image is built on the bases the builder pulls, each pinned by digest', async () => {
  const { dockerfileBases } = await import('./build-image.mjs')
  const { DOCKERFILES } = await import('./common.mjs')
  const { BASES: bases } = await import('../../packages/infra/src/toolchains.ts')
  assert.deepEqual(Object.keys(bases).sort(), Object.keys(DOCKERFILES).sort())
  for (const [component, file] of Object.entries(DOCKERFILES)) {
    const named = dockerfileBases(readFileSync(join(ROOT, file), 'utf8'))
    assert.deepEqual(named, bases[component], component)
    for (const base of named) assert.match(base, /^public\.ecr\.aws\/[^@]+@sha256:[0-9a-f]{64}$/, base)
  }
  // A base named by tag alone, or a stage of the Dockerfile's own, is no pinned base.
  assert.throws(() => dockerfileBases('FROM --platform=linux/arm64 node:26 AS runtime\n'), /not pinned/)
  assert.deepEqual(
    dockerfileBases(`FROM ${bases.runtime[0]} AS runtime\nFROM runtime AS development\n`),
    bases.runtime.slice(0, 1)
  )
})

test('the control image holds the release executables of the control steps and compiles nothing, with no Node.js', async () => {
  const { COMMANDS } = await import('./build-server.mjs')
  const { CONTROL_COMMANDS } = await import('./build-image.mjs')
  const { CONTROL_COMMANDS: functions } = await import('../../packages/infra/src/lambda-packages.ts')
  assert.doesNotMatch(
    readFileSync(join(ROOT, 'server/Control.Dockerfile'), 'utf8'),
    /cargo|rustc|\bgcc\b|\bnode\b|npm|\bbun\b/
  )
  // The executables of the release's one build; each function's command is one of them.
  assert.deepEqual(Object.keys(CONTROL_COMMANDS), COMMANDS.worker)
  assert.deepEqual(functions, {
    dispatcher: CONTROL_COMMANDS.dispatcher,
    conductorStep: CONTROL_COMMANDS['conductor-step'],
  })
})

test('the Code Runtime release image compiles nothing and holds no development executable', () => {
  const file = readFileSync(join(ROOT, 'packages/runner/AgentCore.Dockerfile'), 'utf8')
  assert.doesNotMatch(file, /cargo|rustc|\bgcc\b/)
  assert.doesNotMatch(
    file.slice(0, file.indexOf('FROM runtime AS development')),
    /runtime-development|runtime-verify|fixtureserver/
  )
})

test('the control image probe accepts its revision, git and every command failing closed, and nothing less', async () => {
  const { CONTROL_COMMANDS, validControlProbe } = await import('./build-image.mjs')
  const answer = { errorType: 'ControlStepFailure', errorMessage: 'not_ready' }
  const result = {
    revision,
    git: 'git version 2.50.1',
    commands: Object.fromEntries(Object.keys(CONTROL_COMMANDS).map((name) => [name, answer])),
  }
  assert.equal(validControlProbe(result, revision), true)
  for (const change of [
    (value) => (value.revision = configurationRevision),
    (value) => (value.git = ''),
    (value) => (value.commands.dispatcher = null),
    (value) => (value.commands['conductor-step'] = { errorType: 'Runtime.ExitError' }),
    (value) => delete value.commands['conductor-step'],
  ]) {
    const changed = structuredClone(result)
    change(changed)
    assert.equal(validControlProbe(changed, revision), false)
  }
})

test("an image's proof lists every OS package its package manager reports, and an unreadable list fails", async () => {
  const { PACKAGE_QUERIES, osPackages } = await import('./build-image.mjs')
  assert.deepEqual(
    Object.fromEntries(
      Object.entries(PACKAGE_QUERIES).map(([component, query]) => [component, query.manager])
    ),
    { worker: 'rpm', runtime: 'dpkg' }
  )
  // Two packages of one name stay apart, and the list does not depend on the order the database printed it in.
  const text =
    'git\t2.50.1-1.amzn2023.0.1\taarch64\ngpg-pubkey\td832f075-6a12\t(none)\n' +
    'bash\t5.2.15-1.amzn2023.0.2\taarch64\ngpg-pubkey\t1a2b3c4d-6a12\t(none)\n'
  const listed = osPackages('rpm', text)
  assert.equal(listed.manager, 'rpm')
  assert.deepEqual(
    listed.packages.map((item) => `${item.name} ${item.version} ${item.architecture}`).sort(),
    [
      'bash 5.2.15-1.amzn2023.0.2 aarch64',
      'git 2.50.1-1.amzn2023.0.1 aarch64',
      'gpg-pubkey 1a2b3c4d-6a12 (none)',
      'gpg-pubkey d832f075-6a12 (none)',
    ]
  )
  assert.deepEqual(osPackages('rpm', text.split('\n').reverse().join('\n')), listed)
  for (const unreadable of ['', '\n', 'git\t2.50.1\n', 'git\t2.50.1\taarch64\textra\n'])
    assert.throws(() => osPackages('rpm', unreadable))
})

test("a release takes the installation's OpenAI model and refuses another model family", () => {
  const fixture = releaseFixture()
  // The same release for another OpenAI profile: its id, profile, foundation model and IAM scope all move.
  const moved = (value) =>
    JSON.parse(
      JSON.stringify(value)
        .replaceAll('global.openai.gpt-6.1-sol', 'us.openai.gpt-6.2')
        .replaceAll('openai.gpt-6.1-sol', 'openai.gpt-6.2')
    )
  const expected = moved(fixture.expected)
  const evidence = moved(fixture.evidence)
  assert.equal(verifyRelease(expected, evidence).awsCallsPerformed, false)
  const foreign = structuredClone(expected)
  foreign.model.id = 'global.anthropic.claude'
  assert.throws(() => verifyRelease(foreign, evidence), /Bedrock model identity mismatch/)
  const mismatched = structuredClone(expected)
  mismatched.model.foundationModelArns = ['arn:aws:bedrock:::foundation-model/openai.gpt-6.1-sol']
  assert.throws(() => verifyRelease(mismatched, evidence), /Bedrock/)
})

test('a release lets the control steps call no Bedrock model', () => {
  const { expected, evidence } = releaseFixture()
  // A ticket's review is its analysis in a runtime session: any model grant on the control steps fails the release.
  const grants = [
    {
      Effect: 'Allow',
      Action: ['bedrock:InvokeModel', 'bedrock:InvokeModelWithResponseStream'],
      Resource: [expected.model.inferenceProfileArn, ...expected.model.foundationModelArns],
    },
    { Effect: 'Allow', Action: 'bedrock:GetInferenceProfile', Resource: expected.model.inferenceProfileArn },
  ]
  for (const grant of grants) {
    const value = structuredClone(evidence)
    value.roles.controlSteps.inlinePolicies[0].Statement.push(grant)
    assert.throws(() => verifyRelease(expected, value), /Control steps may not call a Bedrock model/)
  }
})

test('the installation command refuses a change set that would lose data', async () => {
  const { dataLosses, retainedIds } = await import('./deploy/rules.mjs')
  const deployedRetained = retainedIds({
    Resources: {
      Store: { Type: 'AWS::DynamoDB::Table', DeletionPolicy: 'Retain', UpdateReplacePolicy: 'Retain' },
      Artifacts: { Type: 'AWS::S3::Bucket', DeletionPolicy: 'Retain' },
      Function: { Type: 'AWS::Lambda::Function' },
    },
  })
  assert.deepEqual([...deployedRetained].sort(), ['Artifacts', 'Store'])
  const change = (Action, LogicalResourceId, ResourceType, Replacement) => ({
    ResourceChange: { Action, LogicalResourceId, ResourceType, Replacement },
  })
  const losses = (changes) => dataLosses(changes, { deployedRetained })
  // A release's new Lambda versions (retained, replaced), code updates, new resources and detaching a retained
  // data resource are safe.
  assert.deepEqual(
    losses([
      change('Modify', 'ApiVersion', 'AWS::Lambda::Version', 'True'),
      change('Modify', 'Function', 'AWS::Lambda::Function', 'False'),
      change('Add', 'Bucket', 'AWS::S3::Bucket'),
      change('Remove', 'Artifacts', 'AWS::S3::Bucket'),
      change('Modify', 'Store', 'AWS::DynamoDB::Table', 'False'),
      // Disabling the installation agent removes its password, a credential the installation recreates.
      change('Remove', 'InstallationAgentPassword', 'AWS::SecretsManager::Secret'),
    ]),
    []
  )
  assert.deepEqual(losses([change('Remove', 'DataSecret', 'AWS::SecretsManager::Secret')]), [
    'Remove DataSecret (AWS::SecretsManager::Secret)',
  ])
  // Replacing a data resource, and deleting one that was not retained, stop the command.
  assert.deepEqual(
    losses([
      change('Modify', 'Store', 'AWS::DynamoDB::Table', 'True'),
      change('Modify', 'Pool', 'AWS::Cognito::UserPool', 'Conditional'),
      change('Remove', 'Scratch', 'AWS::S3::Bucket'),
    ]),
    [
      'Modify Store (AWS::DynamoDB::Table)',
      'Modify Pool (AWS::Cognito::UserPool)',
      'Remove Scratch (AWS::S3::Bucket)',
    ]
  )
})

test('the installation command keeps the recovery period and an adopted table as Foundation parameters', async () => {
  const { canonicalReport, foundationParameters, parseArguments, platformParameters } =
    await import('./deploy/rules.mjs')
  const table = 'MiloFoundation-CanonicalStore-1A2B-restored'
  // Omitted, each keeps the deployed value (or the default of 35 days and the created table).
  assert.deepEqual(foundationParameters(parseArguments([]), null), {})
  assert.deepEqual(foundationParameters(parseArguments(['--space', 'ops']), null), {
    ObservabilitySpace: 'ops',
  })
  assert.deepEqual(foundationParameters(parseArguments(['--backup-retention-days', '7']), null), {
    BackupRetentionDays: '7',
  })
  assert.equal(parseArguments([`--canonical-table=${table}`]).canonicalTable, table)
  assert.deepEqual(foundationParameters(parseArguments([`--canonical-table=${table}`]), table), {
    CanonicalTable: table,
  })
  for (const days of ['1', '35'])
    assert.equal(parseArguments(['--backup-retention-days', days]).backupRetentionDays, days)
  for (const bad of [
    ['--backup-retention-days', '0'],
    ['--backup-retention-days', '-5'],
    ['--backup-retention-days', '3.5'],
    // DynamoDB keeps at most 35 days.
    ['--backup-retention-days', '36'],
    ['--backup-retention-days'],
    ['--canonical-table', 'ab'],
    ['--canonical-table', 'a'.repeat(256)],
    ['--canonical-table', `arn:aws:dynamodb:ap-northeast-1:123456789012:table/${table}`],
    ['--canonical-table', ''],
  ])
    assert.throws(() => parseArguments(bad), undefined, bad.join(' '))
  // Platform takes the table in use from Foundation's output, and its change versions the release.
  const plan = { parameters: { WorkerSourceCommit: 'a'.repeat(40) } }
  const webAcl = 'arn:aws:wafv2:us-east-1:123456789012:global/webacl/milo-cloudfront/0123abcd'
  const created = platformParameters({ plan, webAcl, deployed: null, canonicalTable: 'created' })
  assert.equal(created.CanonicalTable, 'created')
  const restored = platformParameters({ plan, webAcl, deployed: created, canonicalTable: 'restored' })
  assert.equal(restored.CanonicalTable, 'restored')
  assert.notEqual(restored.DeploymentDigest, created.DeploymentDigest)
  const report = (parameters) => canonicalReport({ CanonicalTableName: 'created' }, parameters).join('\n')
  assert.match(report({}), /canonical table: created, .*\n.*last 35 days/)
  assert.match(report({ BackupRetentionDays: '7' }), /last 7 days/)
  // The period is the created table's; an adopted table keeps its own.
  const adopted = report({ CanonicalTable: table, BackupRetentionDays: '7' })
  assert.match(adopted, new RegExp(`canonical table: ${table} \\(adopted`))
  assert.doesNotMatch(adopted, /7 days/)
})

test('the installation command adopts only an active, protected canonical table of its account and Region', async () => {
  const { adoptedTable } = await import('./deploy/rules.mjs')
  const name = 'milo-restored'
  const at = { name, account: '123456789012', region: 'ap-northeast-1' }
  const table = {
    TableName: name,
    TableArn: `arn:aws:dynamodb:ap-northeast-1:123456789012:table/${name}`,
    TableStatus: 'ACTIVE',
    DeletionProtectionEnabled: true,
    KeySchema: [
      { AttributeName: 'pk', KeyType: 'HASH' },
      { AttributeName: 'sk', KeyType: 'RANGE' },
    ],
    AttributeDefinitions: [
      { AttributeName: 'sk', AttributeType: 'S' },
      { AttributeName: 'pk', AttributeType: 'S' },
    ],
  }
  const recovery = (status) => ({
    ContinuousBackupsDescription: {
      ContinuousBackupsStatus: 'ENABLED',
      PointInTimeRecoveryDescription: { PointInTimeRecoveryStatus: status },
    },
  })
  const adopt = (changes, backups = recovery('ENABLED')) =>
    adoptedTable({ described: changes && { Table: { ...table, ...changes } }, backups }, at)
  assert.equal(adopt({}), name)
  for (const [label, changes, message, backups] of [
    ['missing', null, /no DynamoDB table/],
    ['another account', { TableArn: table.TableArn.replace('123456789012', '210987654321') }, /is not/],
    ['another Region', { TableArn: table.TableArn.replace('ap-northeast-1', 'us-east-1') }, /is not/],
    ['another table', { TableName: 'other' }, /is not/],
    ['still restoring', { TableStatus: 'CREATING' }, /CREATING, not ACTIVE/],
    ['being deleted', { TableStatus: 'DELETING' }, /DELETING/],
    ['other keys', { KeySchema: [{ AttributeName: 'id', KeyType: 'HASH' }] }, /keys are not/],
    ['no sort key', { KeySchema: table.KeySchema.slice(0, 1) }, /keys are not/],
    [
      'numeric sort key',
      { AttributeDefinitions: [table.AttributeDefinitions[1], { AttributeName: 'sk', AttributeType: 'N' }] },
      /keys are not/,
    ],
    ['unprotected', { DeletionProtectionEnabled: false }, /deletion protection off/],
    ['no recovery', {}, /point-in-time recovery off/, recovery('DISABLED')],
    ['unknown recovery', {}, /point-in-time recovery off/, null],
  ])
    assert.throws(() => adopt(changes, backups), message, label)
})

test('the installation command derives every Platform parameter and versions a parameter-only change', async () => {
  const { optionParameters, platformParameters, parseArguments } = await import('./deploy/rules.mjs')
  const revision = 'a'.repeat(40)
  const plan = {
    parameters: {
      WorkerSourceCommit: revision,
      RuntimeSourceCommit: 'b'.repeat(40),
      ConfigurationSourceCommit: revision,
    },
  }
  const webAcl = 'arn:aws:wafv2:us-east-1:123456789012:global/webacl/milo-cloudfront/0123abcd'
  const first = platformParameters({ plan, webAcl, operator: 'admin@example.com', deployed: null })
  assert.equal(first.EdgeWebAclArn, webAcl)
  assert.equal(first.OperatorEmail, 'admin@example.com')
  assert.match(first.DeploymentDigest, /^[0-9a-f]{16}$/)
  // A rerun that changes nothing keeps the digest, whether a value came from a default or a deployed stack.
  const defaults = { SourceRoleArns: '', Concurrency: '10' }
  const installed = platformParameters({
    plan,
    webAcl,
    operator: 'admin@example.com',
    deployed: null,
    defaults,
  })
  const rerun = platformParameters({
    plan,
    webAcl,
    operator: 'admin@example.com',
    deployed: installed,
    defaults,
  })
  assert.equal(rerun.DeploymentDigest, installed.DeploymentDigest)
  assert.equal(installed.Concurrency, '10')
  // A first installation that took defaults digests the same as a rerun that reads them back from the stack.
  const {
    BootstrapVersion: _bootstrap,
    DeploymentDigest: _digest,
    ...readBack
  } = { ...installed, BootstrapVersion: '/cdk' }
  assert.equal(
    platformParameters({ plan, webAcl, operator: 'admin@example.com', deployed: readBack, defaults })
      .DeploymentDigest,
    installed.DeploymentDigest
  )
  const { templateDefaults } = await import('./deploy/rules.mjs')
  assert.deepEqual(
    templateDefaults({
      Parameters: {
        BootstrapVersion: { Default: '/cdk' },
        Concurrency: { Default: 10 },
        WorkerSourceCommit: {},
      },
    }),
    { Concurrency: '10' }
  )
  // An update keeps the values set on earlier deployments and changes the digest only when a value changes.
  const deployed = {
    ...first,
    SourceRoleArns: 'arn:aws:iam::123456789012:role/source',
    BootstrapVersion: '/cdk',
  }
  const same = platformParameters({ plan, webAcl, operator: 'admin@example.com', deployed })
  assert.equal(same.SourceRoleArns, 'arn:aws:iam::123456789012:role/source')
  assert.equal(same.BootstrapVersion, undefined)
  const moved = platformParameters({
    plan,
    webAcl,
    operator: 'admin@example.com',
    deployed: { ...deployed, SourceRoleArns: '' },
  })
  assert.notEqual(moved.DeploymentDigest, same.DeploymentDigest)
  assert.equal(
    platformParameters({ plan, webAcl, operator: 'admin@example.com', deployed }).DeploymentDigest,
    same.DeploymentDigest
  )
  assert.deepEqual(parseArguments(['--operator', 'admin@example.com']), {
    namespace: 'milo',
    operator: 'admin@example.com',
    space: '',
    alarmEmail: '',
    backupRetentionDays: '',
    canonicalTable: '',
    sourceRoles: '',
    providerOrigins: '',
    concurrency: '',
    dailyTokenLimit: '',
    sessionStorage: '',
    agent: '',
    canaryProject: undefined,
    dispatch: '',
    inputTokenPrice: undefined,
    cachedInputTokenPrice: undefined,
    outputTokenPrice: undefined,
    runtimeHourPrice: undefined,
    noRollbackTriggers: false,
  })
  assert.equal(parseArguments(['--alarm-email', 'ops@example.com']).alarmEmail, 'ops@example.com')
  // The one flag takes no value, wherever it stands, and is not an option that takes one.
  for (const argv of [
    ['--no-rollback-triggers', '--namespace', 'team-a'],
    ['--namespace', 'team-a', '--no-rollback-triggers'],
  ])
    assert.deepEqual(
      [parseArguments(argv).noRollbackTriggers, parseArguments(argv).namespace],
      [true, 'team-a'],
      argv.join(' ')
    )
  assert.throws(() => parseArguments(['--no-rollback-triggers', 'true', '--namespace', 'team-a']), /true/)
  assert.throws(() => parseArguments(['no-rollback-triggers']), /Unknown or empty option/)
  assert.equal(parseArguments(['--namespace', 'team-a']).namespace, 'team-a')
  for (const bad of [
    ['--namespace', 'Team-A'],
    ['--namespace', 'team--a'],
    ['--namespace', 'team-a-'],
    ['--namespace', 'x'],
    ['--operator', 'nobody'],
    ['--alarm-email', 'nobody'],
    ['--region', 'x'],
    ['--space', 'Bad_Name'],
    ['--source-roles', 'arn:aws:iam::123456789012:role/*'],
    ['--source-roles', 'arn:aws:iam::123456789012:role/a,'],
    ['--provider-origins', 'http://jira.example.com'],
    ['--provider-origins', 'https://a.example.com, https://b.example.com'],
    ['--concurrency', '0'],
    ['--concurrency', '51'],
    ['--concurrency', '2.5'],
    ['--daily-token-limit', '0'],
    ['--daily-token-limit', '1000000000001'],
    ['--daily-token-limit', '4e8'],
    ['--daily-token-limit', '-5'],
    ['--daily-token-limit'],
    ['--session-storage', 'on'],
    ['--agent', 'on'],
    ['--agent', 'true'],
    ['--dispatch', 'true'],
    ['--dispatch', 'false'],
    ['--dispatch', 'off'],
    ['--dispatch'],
    ['--dispatch', ''],
    ['--canary-project', 'a b'],
    ['--canary-project', 'p/1'],
    ['--canary-project'],
    ['--canary-project', '--agent', 'enabled'],
    ['--input-token-price', '-1'],
    ['--cached-input-token-price', '1e3'],
    ['--output-token-price', 'ten'],
    ['--runtime-hour-price', '1.'],
    ['--runtime-hour-price', '.5'],
    ['--input-token-price'],
  ])
    assert.throws(() => parseArguments(bad))
  // The installation's own parameters are options too, so no value is set outside the command: a given value
  // replaces the deployed one (a list included), an omitted one keeps it, and the digest follows the change.
  const role = 'arn:aws:iam::123456789012:role/milo-source'
  const origins = 'https://api.linear.app,https://codecommit.us-east-1.amazonaws.com'
  const options = optionParameters(
    parseArguments([
      '--source-roles',
      role,
      '--provider-origins',
      origins,
      '--concurrency',
      '4',
      '--daily-token-limit',
      '100000000',
      '--session-storage',
      'enabled',
      '--agent',
      'enabled',
    ])
  )
  assert.deepEqual(options, {
    SourceRoleArns: role,
    ProviderOrigins: origins,
    Concurrency: '4',
    DailyTokenLimit: '100000000',
    WorkspaceSessionStorage: 'enabled',
    InstallationAgent: 'enabled',
  })
  assert.deepEqual(optionParameters(parseArguments([])), {})
  const configured = platformParameters({ plan, webAcl, options, deployed })
  assert.equal(configured.SourceRoleArns, role)
  assert.equal(configured.ProviderOrigins, origins)
  assert.equal(configured.Concurrency, '4')
  assert.equal(configured.WorkspaceSessionStorage, 'enabled')
  assert.equal(configured.InstallationAgent, 'enabled')
  assert.notEqual(
    configured.DeploymentDigest,
    platformParameters({ plan, webAcl, deployed }).DeploymentDigest
  )
  const kept = platformParameters({ plan, webAcl, deployed: configured })
  assert.equal(kept.SourceRoleArns, role)
  // The daily token limit stays as deployed until the option names it again.
  assert.equal(kept.DailyTokenLimit, '100000000')
  // The agent stays as deployed until an option names it; a first installation takes the template's default.
  assert.equal(kept.InstallationAgent, 'enabled')
  assert.equal(
    platformParameters({
      plan,
      webAcl,
      options: optionParameters(parseArguments(['--agent', 'disabled'])),
      deployed: configured,
    }).InstallationAgent,
    'disabled'
  )
  assert.equal(
    platformParameters({ plan, webAcl, deployed: null, defaults: { InstallationAgent: 'disabled' } })
      .InstallationAgent,
    'disabled'
  )
  assert.equal(kept.DeploymentDigest, configured.DeploymentDigest)
  const replaced = platformParameters({
    plan,
    webAcl,
    options: optionParameters(parseArguments(['--source-roles', 'arn:aws:iam::123456789012:role/other'])),
    deployed: configured,
  })
  assert.equal(replaced.SourceRoleArns, 'arn:aws:iam::123456789012:role/other')
  assert.equal(replaced.ProviderOrigins, origins)
  // `--dispatch` is the installation-wide stop: disabled sets DispatchEnabled to false, enabled resumes, and an
  // update that does not name it keeps the deployed value, a first installation the template's default.
  const { dispatchReport } = await import('./deploy/rules.mjs')
  assert.deepEqual(optionParameters(parseArguments(['--dispatch', 'disabled'])), { DispatchEnabled: 'false' })
  assert.deepEqual(optionParameters(parseArguments(['--dispatch=enabled'])), { DispatchEnabled: 'true' })
  const stopped = platformParameters({
    plan,
    webAcl,
    options: optionParameters(parseArguments(['--dispatch', 'disabled'])),
    deployed: configured,
  })
  assert.equal(stopped.DispatchEnabled, 'false')
  assert.notEqual(stopped.DeploymentDigest, configured.DeploymentDigest)
  assert.equal(platformParameters({ plan, webAcl, deployed: stopped }).DispatchEnabled, 'false')
  assert.equal(
    platformParameters({
      plan,
      webAcl,
      options: optionParameters(parseArguments(['--dispatch', 'enabled'])),
      deployed: stopped,
    }).DispatchEnabled,
    'true'
  )
  assert.equal(
    platformParameters({ plan, webAcl, deployed: null, defaults: { DispatchEnabled: 'true' } })
      .DispatchEnabled,
    'true'
  )
  // A stopped installation says so, and how to resume; a dispatching one adds nothing.
  assert.match(
    dispatchReport(stopped).join('\n'),
    /DISABLED.*running conductors keep stepping.*--dispatch enabled/
  )
  assert.deepEqual(dispatchReport({ DispatchEnabled: 'true' }), [])
  assert.deepEqual(dispatchReport(null), [])
  // The release plan's commits and the Edge web ACL are the command's own; no option overrides them.
  assert.equal(
    platformParameters({ plan, webAcl, options: { WorkerSourceCommit: 'c'.repeat(40) }, deployed: null })
      .WorkerSourceCommit,
    revision
  )
  // The canary project is set by its option and kept by an update that does not name it; an empty value, given
  // either way, turns the canary off.
  const canaryProject = '0f8e6c1a-2b3d-4e5f-8a9b-0c1d2e3f4a5b'
  assert.deepEqual(optionParameters(parseArguments(['--canary-project', canaryProject])), {
    CanaryProject: canaryProject,
  })
  assert.equal(parseArguments([`--canary-project=${canaryProject}`]).canaryProject, canaryProject)
  const canary = platformParameters({
    plan,
    webAcl,
    options: optionParameters(parseArguments(['--canary-project', canaryProject])),
    deployed: configured,
  })
  assert.equal(canary.CanaryProject, canaryProject)
  assert.notEqual(canary.DeploymentDigest, configured.DeploymentDigest)
  assert.equal(platformParameters({ plan, webAcl, deployed: canary }).CanaryProject, canaryProject)
  for (const argv of [['--canary-project', ''], ['--canary-project=']]) {
    assert.deepEqual(optionParameters(parseArguments(argv)), { CanaryProject: '' }, argv.join(' '))
    assert.equal(
      platformParameters({ plan, webAcl, options: optionParameters(parseArguments(argv)), deployed: canary })
        .CanaryProject,
      '',
      argv.join(' ')
    )
  }
  // The four prices are set by their options and kept by an update that does not name them; an empty value
  // unsets one. No price has a default.
  const priced = platformParameters({
    plan,
    webAcl,
    options: optionParameters(
      parseArguments([
        '--input-token-price',
        '2.5',
        '--cached-input-token-price=0.25',
        '--output-token-price',
        '10',
        '--runtime-hour-price',
        '0.0895',
      ])
    ),
    deployed: configured,
  })
  assert.deepEqual(
    [priced.InputTokenPrice, priced.CachedInputTokenPrice, priced.OutputTokenPrice, priced.RuntimeHourPrice],
    ['2.5', '0.25', '10', '0.0895']
  )
  assert.notEqual(priced.DeploymentDigest, configured.DeploymentDigest)
  assert.equal(platformParameters({ plan, webAcl, deployed: priced }).OutputTokenPrice, '10')
  assert.equal(platformParameters({ plan, webAcl, deployed: null }).InputTokenPrice, undefined)
  assert.deepEqual(optionParameters(parseArguments(['--runtime-hour-price', ''])), { RuntimeHourPrice: '' })
  assert.equal(
    platformParameters({
      plan,
      webAcl,
      options: optionParameters(parseArguments(['--runtime-hour-price='])),
      deployed: priced,
    }).RuntimeHourPrice,
    ''
  )
  // Only the canary project and the prices may be given empty: other options keep refusing an empty value.
  assert.throws(() => parseArguments(['--concurrency', '']), /Unknown or empty option/)
  assert.throws(() => parseArguments(['--alarm-email=']), /Unknown or empty option/)
  // The alarm email subscribes once given and is kept by later updates that do not name one.
  const alarmed = platformParameters({ plan, webAcl, alarmEmail: 'ops@example.com', deployed: null })
  assert.equal(alarmed.AlarmEmail, 'ops@example.com')
  assert.equal(platformParameters({ plan, webAcl, deployed: alarmed }).AlarmEmail, 'ops@example.com')
  assert.equal(platformParameters({ plan, webAcl, deployed: null }).AlarmEmail, undefined)
})

test('an update keeps the work model the installation runs unless MILO_MODEL names another, and says so', async () => {
  const { deployedModel, workModel } = await import('./deploy/rules.mjs')
  const runtime = (model) => ({
    Resources: {
      Api: { Type: 'AWS::Lambda::Function', Properties: { Environment: { Variables: { MILO_MODEL: 'x' } } } },
      CodeRuntime: {
        Type: 'AWS::BedrockAgentCore::Runtime',
        Properties: { EnvironmentVariables: { MILO_MODEL: model, MILO_MODEL_PROVIDER: 'bedrock-runtime' } },
      },
    },
  })
  const fallback = 'global.openai.default'
  const chosen = 'us.openai.chosen'
  // Only the Code Runtime's own environment names the model.
  assert.equal(deployedModel(runtime(chosen)), chosen)
  assert.equal(deployedModel({ Resources: { Api: runtime('x').Resources.Api } }), undefined)
  assert.equal(deployedModel(null), undefined)
  // An update without MILO_MODEL keeps the deployed model, never the default.
  const kept = workModel({ deployed: chosen, installed: true, fallback })
  assert.equal(kept.model, chosen)
  assert.match(kept.report.join('\n'), /us\.openai\.chosen, kept from the deployed installation/)
  // A first installation takes the default and says so; MILO_MODEL chooses another.
  assert.equal(workModel({ installed: false, fallback }).model, fallback)
  assert.match(workModel({ installed: false, fallback }).report[0], /the default/)
  assert.equal(workModel({ requested: chosen, installed: false, fallback }).model, chosen)
  // MILO_MODEL equal to the deployed model changes nothing; a different one is printed as a change.
  assert.deepEqual(workModel({ requested: chosen, deployed: chosen, installed: true, fallback }).report, [
    `work model: ${chosen} (MILO_MODEL)`,
  ])
  const changed = workModel({ requested: fallback, deployed: chosen, installed: true, fallback })
  assert.equal(changed.model, fallback)
  assert.match(changed.report[0], /CHANGES from us\.openai\.chosen to global\.openai\.default/)
  // A deployed Platform whose model cannot be read stops the command rather than fall back to the default.
  assert.throws(
    () => workModel({ deployed: undefined, installed: true, fallback }),
    /set MILO_MODEL.*Nothing was changed/
  )
  assert.equal(workModel({ requested: chosen, installed: true, fallback }).model, chosen)
})

test('a deployment says whether it updates or creates an installation, and refuses a likely wrong default Region', async () => {
  const { installationReport, stackParameters } = await import('./deploy/rules.mjs')
  const at = { namespace: 'team-a', region: 'ap-northeast-1' }
  // An update names the namespace and the Region.
  assert.deepEqual(installationReport({ ...at, explicit: true, installed: true, edge: true }), [
    'installation: updating namespace team-a in ap-northeast-1 (MILO_REGION)',
  ])
  assert.match(
    installationReport({ ...at, explicit: false, installed: true, edge: true })[0],
    /MILO_REGION unset, the default Region/
  )
  // A first installation with the defaults still proceeds, loudly naming what every update must give.
  const fresh = installationReport({ ...at, explicit: false, installed: false, edge: false }).join('\n')
  assert.match(fresh, /^NEW INSTALLATION: namespace team-a has no stacks in ap-northeast-1/)
  assert.match(fresh, /--namespace team-a and MILO_REGION=ap-northeast-1/)
  // The namespace's Edge stack without its Region's stacks: installed elsewhere. The default Region stops the
  // command before anything is created; a Region MILO_REGION chose proceeds with a warning.
  assert.throws(
    () => installationReport({ ...at, explicit: false, installed: false, edge: true }),
    (error) =>
      error.message.includes('most likely installed in another Region') &&
      error.message.includes('MILO_REGION=ap-northeast-1') &&
      error.message.includes('Nothing was created')
  )
  const second = installationReport({ ...at, explicit: true, installed: false, edge: true }).join('\n')
  assert.match(second, /NEW INSTALLATION/)
  assert.match(second, /WARNING: namespace team-a already has its Edge stack/)
  // The deployed parameters come from the described stack; no stack is a first deployment.
  assert.equal(stackParameters(null), null)
  assert.deepEqual(stackParameters({ Parameters: [{ ParameterKey: 'Concurrency', ParameterValue: '4' }] }), {
    Concurrency: '4',
  })
})

test('the installation command reports the installation agent without its password', async () => {
  const { agentReport } = await import('./deploy/rules.mjs')
  assert.deepEqual(agentReport({ PublicUrl: 'https://example.cloudfront.net' }, 'ap-northeast-1'), [])
  const arn = 'arn:aws:secretsmanager:ap-northeast-1:123456789012:secret:InstallationAgentPassword-AbCdEf'
  const lines = agentReport(
    {
      InstallationAgentClientId: 'agent-client',
      InstallationAgentUsername: 'installation-agent@milo.invalid',
      InstallationAgentSecretArn: arn,
      // Not an output the stack has; a value beside the agent's outputs is never printed.
      InstallationAgentPassword: 'password-sentinel',
    },
    'ap-northeast-1'
  )
  const text = lines.join('\n')
  for (const value of ['agent-client', 'installation-agent@milo.invalid', arn, 'ap-northeast-1'])
    assert.ok(text.includes(value), value)
  assert.ok(!text.includes('password-sentinel'))
})

test('a deployment refuses to start, or to deploy Platform, while another operation changes a stack', async () => {
  const { requireSettledStacks } = await import('./deploy/rules.mjs')
  const at = (name, StackStatus, region = 'ap-northeast-1') => ({
    name,
    region,
    stack: StackStatus ? { StackName: name, StackStatus } : null,
  })
  // Settled stacks, missing ones and a new stack whose first change set was never executed do not stop it.
  for (const status of [
    'CREATE_COMPLETE',
    'UPDATE_COMPLETE',
    'UPDATE_ROLLBACK_COMPLETE',
    'UPDATE_FAILED',
    'ROLLBACK_COMPLETE',
    'REVIEW_IN_PROGRESS',
    null,
  ])
    requireSettledStacks([at('TeamAFoundation', 'UPDATE_COMPLETE'), at('TeamAPlatform', status)])
  for (const status of [
    'CREATE_IN_PROGRESS',
    'UPDATE_IN_PROGRESS',
    'UPDATE_COMPLETE_CLEANUP_IN_PROGRESS',
    'UPDATE_ROLLBACK_IN_PROGRESS',
    'UPDATE_ROLLBACK_COMPLETE_CLEANUP_IN_PROGRESS',
    'ROLLBACK_IN_PROGRESS',
    'DELETE_IN_PROGRESS',
    'IMPORT_IN_PROGRESS',
    'IMPORT_ROLLBACK_IN_PROGRESS',
  ])
    assert.throws(
      () => requireSettledStacks([at('TeamAFoundation', 'UPDATE_COMPLETE'), at('TeamAPlatform', status)]),
      (error) =>
        error.message.includes(`TeamAPlatform (ap-northeast-1): ${status}`) &&
        !error.message.includes('TeamAFoundation') &&
        error.message.includes('--stack-name TeamAPlatform --region ap-northeast-1') &&
        error.message.includes('use bun run cloud:deploy again') &&
        error.message.includes('Nothing was built or changed.')
    )
  // Every busy stack is named with its Region; the check before Platform says what the run already did.
  assert.throws(
    () =>
      requireSettledStacks(
        [at('TeamAEdge', 'UPDATE_IN_PROGRESS', 'us-east-1'), at('TeamAPlatform', 'DELETE_IN_PROGRESS')],
        'Platform was not changed.'
      ),
    (error) =>
      error.message.includes('TeamAEdge (us-east-1): UPDATE_IN_PROGRESS') &&
      error.message.includes('TeamAPlatform (ap-northeast-1): DELETE_IN_PROGRESS') &&
      error.message.endsWith('Platform was not changed.')
  )
})

test('the deployment checks every stack before it builds and Platform again just before deploying it', () => {
  const source = readFileSync(join(ROOT, 'scripts/cloud/deploy.mjs'), 'utf8')
  const start = source.indexOf('requireSettledStacks([')
  const platform = source.indexOf("step('Deploying Platform')")
  assert.ok(start > source.indexOf("step('Checking the installation')"))
  assert.ok(start < source.indexOf("step('Preparing the CDK environments"))
  for (const name of ['names.foundation', 'names.edge', 'names.platform'])
    assert.ok(source.slice(start, source.indexOf('])', start)).includes(name), name)
  const recheck = source.indexOf('requireSettledStacks(', platform)
  assert.ok(recheck > platform && recheck < source.indexOf('stack.deploy(names.platform', platform))
  assert.ok(source.slice(recheck, source.indexOf(')\n', recheck)).includes('described(names.platform'))
})

test('the installation command reads a deployment outcome from the stack status alone', async () => {
  const { stackOutcome } = await import('./deploy/rules.mjs')
  for (const status of ['CREATE_COMPLETE', 'UPDATE_COMPLETE']) assert.equal(stackOutcome(status), 'succeeded')
  // A failed creation, or a rollback that failed itself, ends at once.
  for (const status of [
    'CREATE_FAILED',
    'ROLLBACK_IN_PROGRESS',
    'ROLLBACK_COMPLETE',
    'UPDATE_FAILED',
    'UPDATE_ROLLBACK_FAILED',
  ])
    assert.equal(stackOutcome(status), 'failed')
  // An update CloudFormation rolls back ends once its previous deployment is back.
  for (const status of ['UPDATE_ROLLBACK_IN_PROGRESS', 'UPDATE_ROLLBACK_COMPLETE_CLEANUP_IN_PROGRESS'])
    assert.equal(stackOutcome(status), 'rolling back')
  assert.equal(stackOutcome('UPDATE_ROLLBACK_COMPLETE'), 'rolled back')
  for (const status of [
    'CREATE_IN_PROGRESS',
    'UPDATE_IN_PROGRESS',
    'UPDATE_COMPLETE_CLEANUP_IN_PROGRESS',
    'REVIEW_IN_PROGRESS',
  ])
    assert.equal(stackOutcome(status), 'running')
})

const alarmTemplate = (namespace = 'milo') => ({
  Resources: {
    ApiErrorsAlarm: {
      Type: 'AWS::CloudWatch::Alarm',
      Properties: { AlarmName: `${namespace}-api-errors` },
    },
    DispatcherErrorsAlarm: {
      Type: 'AWS::CloudWatch::Alarm',
      Properties: { AlarmName: `${namespace}-dispatcher-errors` },
    },
    ConductorStepErrorsAlarm: {
      Type: 'AWS::CloudWatch::Alarm',
      Properties: { AlarmName: `${namespace}-conductor-step-errors` },
    },
    ConductorExecutionsFailedAlarm: {
      Type: 'AWS::CloudWatch::Alarm',
      Properties: { AlarmName: `${namespace}-conductor-executions-failed` },
    },
    // Not a rollback alarm, and an alarm that exists only under a condition is never one.
    DispatcherSilentAlarm: {
      Type: 'AWS::CloudWatch::Alarm',
      Condition: 'DispatchIsEnabled',
      Properties: { AlarmName: `${namespace}-dispatcher-silent` },
    },
  },
})
const described = (name, state = 'OK') => ({
  AlarmName: name,
  AlarmArn: `arn:aws:cloudwatch:ap-northeast-1:123456789012:alarm:${name}`,
  StateValue: state,
})

test('Platform rolls back on its core alarms that exist, and an alarm already in ALARM stops the release', async () => {
  const { noRollbackReport, rollbackAlarmNames, rollbackOptions, rollbackReport, rollbackTriggers } =
    await import('./deploy/rules.mjs')
  const names = rollbackAlarmNames(alarmTemplate('team-a'))
  assert.deepEqual(names, [
    'team-a-api-errors',
    'team-a-dispatcher-errors',
    'team-a-conductor-step-errors',
    'team-a-conductor-executions-failed',
  ])
  // A template that no longer declares an alarm leaves it out: CloudFormation fails on a trigger that is gone.
  const fewer = alarmTemplate()
  delete fewer.Resources.ConductorStepErrorsAlarm
  fewer.Resources.DispatcherErrorsAlarm.Condition = 'Something'
  assert.deepEqual(rollbackAlarmNames(fewer), ['milo-api-errors', 'milo-conductor-executions-failed'])
  assert.deepEqual(rollbackAlarmNames(null), [])

  // The first deployment: no alarm exists yet, so there are no triggers, and the options clear earlier ones.
  assert.deepEqual(rollbackTriggers(names, []), [])
  assert.deepEqual(rollbackOptions([]), ['--rollback-trigger-alarm-arns', 'none'])
  assert.deepEqual(rollbackReport([], names), [
    'rollback triggers: none; this Platform deployment does not roll back on an alarm',
    `rollback triggers not yet created: ${names.join(', ')}; this deployment creates them for the next one`,
  ])

  // An update: every existing alarm is a trigger, watched for 10 minutes, two of the alarms' periods.
  const triggers = rollbackTriggers(names, [
    described('team-a-api-errors'),
    described('team-a-dispatcher-errors', 'INSUFFICIENT_DATA'),
    described('team-a-conductor-step-errors'),
    // Another alarm CloudWatch answered with is not a trigger.
    described('other-api-errors', 'ALARM'),
  ])
  assert.deepEqual(
    triggers.map((trigger) => trigger.name),
    ['team-a-api-errors', 'team-a-dispatcher-errors', 'team-a-conductor-step-errors']
  )
  const options = rollbackOptions(triggers)
  assert.deepEqual(options.slice(-2), ['--monitoring-time-minutes', '10'])
  assert.deepEqual(
    options.slice(0, -2),
    triggers.flatMap((trigger) => ['--rollback-trigger-alarm-arns', trigger.arn])
  )
  const report = rollbackReport(triggers, names).join('\n')
  for (const name of triggers.map((trigger) => trigger.name)) assert.ok(report.includes(name), name)
  assert.ok(report.includes('10 minutes'))
  assert.ok(report.includes('not yet created: team-a-conductor-executions-failed'))

  // --no-rollback-triggers deploys without triggers and says so, naming the alarms in ALARM instead of stopping.
  assert.deepEqual(
    noRollbackReport(names, [
      described('team-a-api-errors', 'ALARM'),
      described('team-a-dispatcher-errors'),
      described('other-conductor-step-errors', 'ALARM'),
    ]),
    [
      'rollback triggers: none (--no-rollback-triggers); this Platform deployment does not roll back on an alarm',
      'rollback alarms in ALARM before it: team-a-api-errors',
    ]
  )
  assert.equal(noRollbackReport(names, [])[1], 'rollback alarms in ALARM before it: none')

  // An alarm already alarming would roll the update back at once: the release stops and names it.
  assert.throws(
    () =>
      rollbackTriggers(names, [
        described('team-a-api-errors'),
        described('team-a-conductor-executions-failed', 'ALARM'),
      ]),
    (error) =>
      error.message.includes('team-a-conductor-executions-failed is already in ALARM') &&
      error.message.includes('Platform was not changed')
  )
})

/**
 * A fake AWS CLI and CDK CLI for one stack deployment: `statuses` are the stack statuses the waiter reads in turn,
 * `alarms` what CloudWatch describes.
 */
function deployment({
  statuses,
  events = statuses,
  alarms = [],
  stack = 'MiloPlatform',
  changes = [],
  template = '{}',
}) {
  const calls = []
  const written = []
  let read = -1
  const started = '2026-12-07T00:00:00.000Z'
  const state = () => statuses[Math.min(read, statuses.length - 1)]
  const aws = async (...parts) => {
    calls.push(parts)
    const action = parts.slice(0, 2).join(' ')
    if (action === 'cloudformation describe-change-set')
      return { Status: 'CREATE_COMPLETE', Changes: changes }
    if (action === 'cloudformation get-template') return { TemplateBody: template }
    if (action === 'cloudformation execute-change-set') return null
    if (action === 'cloudformation describe-stacks') {
      read += 1
      const [status, reason] = [state()].flat()
      return {
        Stacks: [
          { StackName: stack, StackStatus: status, StackStatusReason: reason, LastUpdatedTime: started },
        ],
      }
    }
    if (action === 'cloudformation describe-stack-events') {
      if (!events) throw new Error('AccessDenied')
      return {
        // The newest first, as CloudFormation answers.
        StackEvents: events
          .map((one) => [one].flat())
          .map(([ResourceStatus, ResourceStatusReason]) => ({
            LogicalResourceId: stack,
            ResourceStatus,
            ResourceStatusReason,
          }))
          .reverse(),
      }
    }
    if (action === 'cloudwatch describe-alarms') return { MetricAlarms: alarms }
    throw new Error(`unexpected aws ${parts.join(' ')}`)
  }
  const cdkCalls = []
  const cdk = async (...parts) => cdkCalls.push(parts)
  return { aws, cdk, calls, cdkCalls, written, write: (text) => written.push(text) }
}

test('a change set that would replace or delete retained data is never executed', async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const run = async (options) => {
    const fake = deployment({ statuses: ['UPDATE_COMPLETE'], stack: 'MiloFoundation', ...options })
    const result = await stacks({ ...fake, revision, elapsed: () => '+0s', wait: async () => {} })
      .deploy('MiloFoundation', 'ap-northeast-1')
      .catch((error) => error)
    return { result, executed: fake.calls.some((parts) => parts[1] === 'execute-change-set') }
  }
  const change = (Action, ResourceType, Replacement) => ({
    ResourceChange: { Action, LogicalResourceId: 'Canonical', ResourceType, Replacement },
  })
  for (const lost of [
    change('Modify', 'AWS::DynamoDB::Table', 'True'),
    change('Modify', 'AWS::DynamoDB::Table', 'Conditional'),
    change('Remove', 'AWS::DynamoDB::Table'),
  ]) {
    const { result, executed } = await run({ changes: [lost] })
    assert.ok(result instanceof Error, JSON.stringify(lost))
    assert.match(result.message, /Canonical \(AWS::DynamoDB::Table\)/)
    assert.equal(executed, false, JSON.stringify(lost))
  }
  // A change in place, and a table the deployed template retains when it leaves the stack, lose nothing.
  for (const options of [
    { changes: [change('Modify', 'AWS::DynamoDB::Table', 'False')] },
    {
      changes: [change('Remove', 'AWS::DynamoDB::Table')],
      template: JSON.stringify({
        Resources: { Canonical: { Type: 'AWS::DynamoDB::Table', DeletionPolicy: 'Retain' } },
      }),
    },
  ]) {
    const { result, executed } = await run(options)
    assert.ok(!(result instanceof Error), result?.message)
    assert.equal(executed, true)
  }
})

test('a Platform update carries its rollback triggers and waits for the stack to complete', async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const fake = deployment({
    statuses: ['UPDATE_IN_PROGRESS', 'UPDATE_IN_PROGRESS', 'UPDATE_IN_PROGRESS', 'UPDATE_COMPLETE'],
  })
  const deploy = stacks({
    aws: fake.aws,
    cdk: fake.cdk,
    revision,
    elapsed: () => '+0s',
    wait: async () => {},
    write: fake.write,
  })
  const triggers = [described('milo-api-errors'), described('milo-dispatcher-errors')].map((alarm) => ({
    name: alarm.AlarmName,
    arn: alarm.AlarmArn,
  }))
  await deploy.deploy('MiloPlatform', 'ap-northeast-1', { A: '1' }, { triggers })
  // The change set carries the triggers and the monitoring time.
  const [args] = fake.cdkCalls
  assert.ok(args.includes('--no-execute'))
  assert.deepEqual(args.slice(-6), [
    '--rollback-trigger-alarm-arns',
    triggers[0].arn,
    '--rollback-trigger-alarm-arns',
    triggers[1].arn,
    '--monitoring-time-minutes',
    '10',
  ])
  // The command waited until the stack completed.
  assert.equal(fake.calls.filter((parts) => parts[1] === 'describe-stacks').length, 4)
  const output = fake.written.join('')
  assert.ok(
    output.includes('MiloPlatform: no rollback trigger alarmed during the update or the 10 minutes after it')
  )
  assert.ok(output.includes('MiloPlatform: deployed'))
})

test('a Platform update CloudFormation rolls back is reported as rolled back, naming the alarm', async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const fake = deployment({
    statuses: [
      'UPDATE_IN_PROGRESS',
      ['UPDATE_ROLLBACK_IN_PROGRESS', 'Rollback triggered by alarm milo-dispatcher-errors'],
      'UPDATE_ROLLBACK_COMPLETE_CLEANUP_IN_PROGRESS',
      'UPDATE_ROLLBACK_COMPLETE',
    ],
    alarms: [described('milo-api-errors'), described('milo-dispatcher-errors', 'ALARM')],
  })
  const deploy = stacks({
    aws: fake.aws,
    cdk: fake.cdk,
    revision,
    elapsed: () => '+0s',
    wait: async () => {},
    write: fake.write,
  })
  await assert.rejects(
    deploy.deploy(
      'MiloPlatform',
      'ap-northeast-1',
      {},
      {
        triggers: [described('milo-api-errors'), described('milo-dispatcher-errors')].map((alarm) => ({
          name: alarm.AlarmName,
          arn: alarm.AlarmArn,
        })),
      }
    ),
    (error) =>
      error.message.includes('MiloPlatform was rolled back to its previous deployment') &&
      error.message.includes('Rollback trigger in ALARM: milo-dispatcher-errors.') &&
      !error.message.includes('milo-api-errors') &&
      error.message.includes('Rollback triggered by alarm milo-dispatcher-errors')
  )
  // The waiter read the stack until the rollback had finished, and never reported a deployment.
  assert.equal(fake.calls.filter((parts) => parts[1] === 'describe-stacks').length, 4)
  assert.ok(!fake.written.join('').includes('deployed'))
})

test('a rollback that is over before the next read, its alarm back to OK, still says why', async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const fake = deployment({
    statuses: ['UPDATE_IN_PROGRESS', 'UPDATE_ROLLBACK_COMPLETE'],
    events: [
      ['UPDATE_ROLLBACK_IN_PROGRESS', 'an earlier rollback'],
      'UPDATE_ROLLBACK_COMPLETE',
      'UPDATE_IN_PROGRESS',
      ['UPDATE_ROLLBACK_IN_PROGRESS', 'The alarm milo-dispatcher-errors was in ALARM state'],
      'UPDATE_ROLLBACK_COMPLETE',
    ],
    alarms: [described('milo-dispatcher-errors')],
  })
  const { aws, cdk, write } = fake
  const deploy = stacks({ aws, cdk, write, revision, elapsed: () => '+0s', wait: async () => {} })
  const triggers = [{ name: 'milo-dispatcher-errors', arn: described('milo-dispatcher-errors').AlarmArn }]
  await assert.rejects(
    deploy.deploy('MiloPlatform', 'ap-northeast-1', {}, { triggers }),
    (error) =>
      error.message.includes('MiloPlatform was rolled back to its previous deployment') &&
      error.message.includes('CloudFormation: The alarm milo-dispatcher-errors was in ALARM state') &&
      !error.message.includes('an earlier rollback')
  )
})

test('a rollback is reported without the events, with the reason of its status when one was read', async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const message = async (...rolling) => {
    const fake = deployment({
      statuses: ['UPDATE_IN_PROGRESS', ...rolling, 'UPDATE_ROLLBACK_COMPLETE'],
      events: null,
    })
    const deploy = stacks({ ...fake, revision, elapsed: () => '+0s', wait: async () => {} })
    return deploy.deploy('MiloPlatform', 'ap-northeast-1').then(
      () => assert.fail('The rollback was reported as a deployment'),
      (error) => error.message
    )
  }
  const seen = await message(['UPDATE_ROLLBACK_IN_PROGRESS', 'The following resource(s) failed to update'])
  assert.match(seen, /rolled back .* CloudFormation: The following resource\(s\) failed to update$/)
  assert.match(await message(), /rolled back to its previous deployment.*did not take effect\.$/)
})

test('a first Platform deployment clears rollback triggers', async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const fake = deployment({
    statuses: ['CREATE_IN_PROGRESS', 'CREATE_IN_PROGRESS', 'CREATE_COMPLETE'],
  })
  const deploy = stacks({
    aws: fake.aws,
    cdk: fake.cdk,
    revision,
    elapsed: () => '+0s',
    wait: async () => {},
    write: fake.write,
  })
  await deploy.deploy('MiloPlatform', 'ap-northeast-1', {}, { triggers: [] })
  assert.deepEqual(fake.cdkCalls[0].slice(-2), ['--rollback-trigger-alarm-arns', 'none'])
  assert.ok(!fake.cdkCalls[0].includes('--monitoring-time-minutes'))
  assert.ok(!fake.written.join('').includes('no rollback trigger alarmed'))
  // Foundation and Edge deploy without rollback options, keeping whatever their stacks have.
  const other = deployment({ statuses: ['UPDATE_COMPLETE'], stack: 'MiloFoundation' })
  await stacks({ ...other, revision, elapsed: () => '+0s', wait: async () => {} }).deploy(
    'MiloFoundation',
    'ap-northeast-1'
  )
  assert.ok(!other.cdkCalls[0].some((part) => String(part).startsWith('--rollback')))
})

test("only CloudFormation's no-changes answer passes a change set as no changes; a failed read stops the deployment", async () => {
  const { stacks } = await import('./deploy/stacks.mjs')
  const { changeSetOutcome } = await import('./deploy/rules.mjs')
  const run = async (changeSet) => {
    const fake = deployment({ statuses: ['UPDATE_COMPLETE'] })
    const aws = async (...parts) => {
      if (parts[1] !== 'describe-change-set') return fake.aws(...parts)
      fake.calls.push(parts)
      if (changeSet instanceof Error) throw changeSet
      return changeSet
    }
    const result = await stacks({
      aws,
      cdk: fake.cdk,
      revision,
      elapsed: () => '+0s',
      wait: async () => {},
      write: fake.write,
    })
      .deploy('MiloPlatform', 'ap-northeast-1')
      .then(
        () => null,
        (error) => error
      )
    const executed = fake.calls.some((parts) => parts[1] === 'execute-change-set')
    return { error: result, executed, written: fake.written.join('') }
  }
  // Both reasons the CDK CLI takes for no changes: nothing runs.
  for (const reason of [
    "The submitted information didn't contain changes. Submit different information to create a change set.",
    'No updates are to be performed.',
  ]) {
    const none = await run({ Status: 'FAILED', StatusReason: reason })
    assert.equal(none.error, null, reason)
    assert.equal(none.executed, false)
    assert.ok(none.written.includes('MiloPlatform: no changes'))
  }
  // A read the credentials refuse, or that throttling still fails, stops the deployment unexecuted.
  for (const failure of [
    new Error('aws cloudformation describe-change-set failed'),
    Object.assign(new Error('aws cloudformation describe-change-set failed'), {
      errors: 'An error occurred (Throttling) when calling the DescribeChangeSet operation: Rate exceeded',
    }),
  ]) {
    const refused = await run(failure)
    assert.match(refused.error?.message ?? '', /could not be read, so it was not executed/)
    assert.equal(refused.error.cause, failure)
    assert.equal(refused.executed, false)
    assert.ok(!refused.written.includes('no changes'))
  }
  // A change set that failed for another reason, or is not ready, is no "no changes" either.
  const invalid = await run({
    Status: 'FAILED',
    StatusReason: 'Parameter Concurrency failed to satisfy constraint',
  })
  assert.match(
    invalid.error?.message ?? '',
    /is FAILED \(Parameter Concurrency failed .*\), so it was not executed/
  )
  assert.equal(invalid.executed, false)
  const pending = await run({ Status: 'CREATE_IN_PROGRESS', Changes: [] })
  assert.match(pending.error?.message ?? '', /is CREATE_IN_PROGRESS, so it was not executed/)
  assert.equal(pending.executed, false)
  assert.deepEqual(
    [
      { Status: 'CREATE_COMPLETE' },
      { Status: 'FAILED', StatusReason: 'No updates are to be performed.' },
      { Status: 'FAILED' },
      null,
    ].map(changeSetOutcome),
    ['changes', 'none', 'failed', 'failed']
  )
})

test('a change to the verified image build rebuilds every image, and only the image build does', async () => {
  const { releasePlan } = await import('./release-plan.mjs')
  const revision = 'b'.repeat(40)
  const deployed = {
    worker: 'a'.repeat(40),
    runtime: 'a'.repeat(40),
    api: 'a'.repeat(40),
    'deploy-steps': 'a'.repeat(40),
    configuration: 'c'.repeat(40),
  }
  const plan = (paths) => releasePlan({ revision, deployed, changed: () => paths })
  for (const path of [
    'scripts/cloud/build-image.mjs',
    'scripts/cloud/probe-image.cjs',
    'scripts/cloud/tools-context.mjs',
    'scripts/architecture.mjs',
  ])
    assert.deepEqual(plan([path]).images, ['worker', 'runtime'], path)
  // The Lambda zips build without Docker and without the image build.
  for (const path of [
    'scripts/cloud/build-image.mjs',
    'scripts/cloud/probe-image.cjs',
    'scripts/cloud/tools-context.mjs',
  ])
    assert.deepEqual(plan([path]).zips, [], path)
  assert.deepEqual(plan(['scripts/cloud/deploy.mjs']).images, [])
})

test('the Region preflight names every missing service before anything is created', async () => {
  const calls = []
  const aws =
    (answers) =>
    async (...parts) => {
      calls.push(parts.join(' '))
      const answer = answers[parts[0]]
      if (answer instanceof Error) throw answer
      return answer
    }
  const ready = {
    dynamodb: { TableNames: [] },
    'bedrock-agentcore-control': { agentRuntimes: [] },
    bedrock: { status: 'ACTIVE' },
    lambda: { AccountLimit: { ConcurrentExecutions: 1000, UnreservedConcurrentExecutions: 1000 } },
  }
  await preflightRegion({ aws: aws(ready), region: 'ap-northeast-1', model: 'global.openai.gpt-6.1-sol' })
  assert.ok(calls.every((call) => call.endsWith('--region ap-northeast-1')))
  assert.ok(calls.some((call) => call.includes('--inference-profile-identifier global.openai.gpt-6.1-sol')))
  await assert.rejects(
    preflightRegion({
      aws: aws({ ...ready, dynamodb: new Error('no endpoint'), bedrock: { status: 'INACTIVE' } }),
      region: 'af-south-1',
      model: 'global.openai.gpt-6.1-sol',
    }),
    /af-south-1 cannot run this installation.*Amazon DynamoDB, the inference profile global\.openai\.gpt-6\.1-sol \(INACTIVE\).*nothing was created/
  )
})

test("a new installation stops before anything is created when Lambda cannot reserve the dispatcher's concurrency", async () => {
  const calls = []
  const aws =
    (lambda) =>
    async (...parts) => {
      calls.push(parts.join(' '))
      if (parts[0] !== 'lambda')
        return {
          dynamodb: { TableNames: [] },
          'bedrock-agentcore-control': {},
          bedrock: { status: 'ACTIVE' },
        }[parts[0]]
      if (lambda instanceof Error) throw lambda
      return lambda
    }
  const limits = (limit, unreserved) => ({
    AccountLimit: { ConcurrentExecutions: limit, UnreservedConcurrentExecutions: unreserved },
  })
  const preflight = (lambda, installed) =>
    preflightRegion({
      aws: aws(lambda),
      region: 'ap-northeast-1',
      model: 'global.openai.gpt-6.1-sol',
      installed,
    })
  // A new account's limit of 10 leaves no room for a reservation.
  await assert.rejects(
    preflight(limits(10, 10), false),
    /ap-northeast-1 cannot run this installation.*Lambda concurrency for the dispatcher's reservation of 1 \(10 of 10 unreserved, Lambda keeps 10; request a higher Concurrent executions quota\).*nothing was created/
  )
  assert.ok(calls.includes('lambda get-account-settings --region ap-northeast-1'))
  // Other functions' reservations count: 100 unreserved of 1000 cannot give one more.
  await assert.rejects(preflight(limits(1000, 100), false), /\(100 of 1000 unreserved, Lambda keeps 100;/)
  await preflight(limits(1000, 101), false)
  // Settings these credentials cannot read stop the installation like the other checks.
  await assert.rejects(preflight(new Error('AccessDenied'), false), /: the Lambda account settings\. /)
  // An installed Platform already holds the reservation: the settings are not read.
  calls.length = 0
  await preflight(new Error('AccessDenied'), true)
  assert.ok(!calls.some((call) => call.startsWith('lambda ')))
})

test('only a Platform whose first creation completed counts as holding its resources', () => {
  assert.equal(stackCreated(null), false)
  for (const status of ['REVIEW_IN_PROGRESS', 'CREATE_FAILED', 'ROLLBACK_COMPLETE', 'ROLLBACK_FAILED'])
    assert.equal(stackCreated({ StackStatus: status }), false, status)
  for (const status of [
    'CREATE_COMPLETE',
    'UPDATE_COMPLETE',
    'UPDATE_ROLLBACK_COMPLETE',
    'UPDATE_IN_PROGRESS',
  ])
    assert.equal(stackCreated({ StackStatus: status }), true, status)
})

/** The AWS CLI's kind of a retained resource type, as the stand-in account files them. */
const removalKind = (type) =>
  ({
    'AWS::BedrockAgentCore::Runtime': 'runtime',
    'AWS::Lambda::Version': 'lambda',
    'AWS::Cognito::UserPool': 'pool',
    'AWS::DynamoDB::Table': 'table',
    'AWS::S3::Bucket': 's3',
    'AWS::SecretsManager::Secret': 'secret',
    'AWS::ECR::Repository': 'ecr',
    'AWS::Logs::LogGroup': 'logs',
    'AWS::IAM::Role': 'iam',
  })[type] ?? 'other'

/**
 * An account with installations of the given namespaces, the Region's shared spans log group and the CDK
 * bootstrap stack, for the removal command. `aws` fails like the AWS CLI; `find` answers null for what does not
 * exist. Deleting an Edge stack fails `edgeFailures` times. `adopted` names the table that the installations use
 * instead of the one their stack created.
 */
async function removalAccount(
  namespaces,
  { region = 'ap-northeast-1', edgeFailures = 0, bucketVersions = 2, adopted = null } = {}
) {
  const { NOT_FOUND } = await import('./deploy/shell.mjs')
  const { CANONICAL_TABLE, stackNames } = await import('../../packages/infra/src/config.ts')
  const calls = []
  const existing = new Set(['logs|aws/spans', 'iam|someone-elses-role'])
  const stacks = []
  let clock = 0
  let failures = edgeFailures
  const missing = (errors = 'An error occurred (ResourceNotFoundException)') =>
    Object.assign(new Error('aws failed'), { errors })
  const item = (Type, physicalId, DeletionPolicy, Properties = {}) => ({
    Type,
    physicalId,
    DeletionPolicy,
    Properties,
  })
  const add = (name, at, resources) => {
    const id = `arn:aws:cloudformation:${at}:${account}:stack/${name}/${stacks.length}`
    stacks.push({ id, name, region: at, status: 'UPDATE_COMPLETE', resources })
    for (const resource of Object.values(resources))
      if (resource.DeletionPolicy) existing.add(`${removalKind(resource.Type)}|${resource.physicalId}`)
  }
  if (adopted) existing.add(`table|${adopted}`)
  add('CDKToolkit', region, { StagingBucket: item('AWS::S3::Bucket', 'cdk-staging', 'Retain') })
  for (const namespace of namespaces) {
    const names = stackNames(namespace)
    const lambda = (at, name) => `arn:aws:lambda:${at}:${account}:function:${name}`
    add(names.platform, region, {
      ApiFunction: item('AWS::Lambda::Function', `${namespace}-management-api`, undefined, {
        FunctionName: `${namespace}-management-api`,
      }),
      DispatcherFunction: item('AWS::Lambda::Function', `${namespace}-dispatcher`, undefined, {
        FunctionName: `${namespace}-dispatcher`,
      }),
      UserPool6BA7E5F2: item('AWS::Cognito::UserPool', `${region}_${namespace}`, 'Retain'),
      CodeRuntime: item('AWS::BedrockAgentCore::Runtime', `${namespace}_code-abc`, 'RetainExceptOnCreate'),
      ApiLogs3D05D88B: item(
        'AWS::Logs::LogGroup',
        `/aws/lambda/${namespace}-management-api`,
        'RetainExceptOnCreate'
      ),
      ApiVersion: item(
        'AWS::Lambda::Version',
        `${lambda(region, `${namespace}-management-api`)}:3`,
        'Retain'
      ),
      WebAssets27872646: item('AWS::S3::Bucket', `${namespace}-web`, 'Retain'),
      Distribution: item('AWS::CloudFront::Distribution', 'E123', undefined),
    })
    add(names.foundation, region, {
      ImageBuilder: item('AWS::CodeBuild::Project', `${namespace}-image-builder`, undefined, {
        Name: `${namespace}-image-builder`,
      }),
      CanonicalStore: item('AWS::DynamoDB::Table', `${namespace}-table`, 'Retain'),
      Artifacts82DD59A1: item('AWS::S3::Bucket', `${namespace}-artifacts`, 'Retain'),
      DataSecret: item(
        'AWS::SecretsManager::Secret',
        `arn:aws:secretsmanager:${region}:${account}:secret:${namespace}/data-encryption-x`,
        'RetainExceptOnCreate'
      ),
      WorkerRepositoryA1B2C3D4: item('AWS::ECR::Repository', `${namespace}/worker`, 'RetainExceptOnCreate'),
      OmniDataAccess3A95A5C8: item('AWS::IAM::Role', `${namespace}-omni-access`, 'Retain'),
      // A role a template retains, which a data deletion removes after the Code Runtime that runs with it.
      CodeRuntimeRole: item('AWS::IAM::Role', `${namespace}-code-runtime`, 'Retain'),
      SharedObservability: item('Custom::MiloSharedObservability', 'shared-observability', undefined),
    })
    add(names.edge, 'us-east-1', {
      WebAcl: item('AWS::WAFv2::WebACL', `${namespace}-cloudfront|id|CLOUDFRONT`, undefined, {
        Name: `${namespace}-cloudfront`,
      }),
    })
  }
  const versions = new Map(
    [...existing].filter((key) => key.startsWith('s3|')).map((key) => [key.slice(3), bucketVersions])
  )

  const aws = async (...parts) => {
    calls.push(parts)
    const [service, operation] = parts
    const value = (flag) => parts[parts.indexOf(flag) + 1]
    const at = value('--region')
    const stackOf = (reference) => {
      const found =
        stacks.find((stack) => stack.id === reference) ??
        stacks.find(
          (stack) => stack.name === reference && stack.region === at && stack.status !== 'DELETE_COMPLETE'
        )
      if (!found)
        throw missing(`An error occurred (ValidationError): Stack with id ${reference} does not exist`)
      return found
    }
    const exists = (kind, id) => {
      if (!existing.has(`${kind}|${id}`)) throw missing()
      return {}
    }
    const gone = (kind, id) => {
      exists(kind, id)
      existing.delete(`${kind}|${id}`)
      return null
    }
    switch (`${service} ${operation}`) {
      case 'cloudformation describe-stacks': {
        const stack = stackOf(value('--stack-name'))
        return {
          Stacks: [
            {
              StackId: stack.id,
              StackName: stack.name,
              StackStatus: stack.status,
              StackStatusReason: stack.reason,
              Parameters: [{ ParameterKey: CANONICAL_TABLE.parameter, ParameterValue: adopted ?? '' }],
              Outputs: [{ OutputKey: CANONICAL_TABLE.output, OutputValue: adopted ?? '' }],
            },
          ],
        }
      }
      case 'cloudformation list-stacks':
        return {
          StackSummaries: stacks
            .filter((stack) => stack.region === at && stack.status === value('--stack-status-filter'))
            .map((stack) => ({ StackId: stack.id, StackName: stack.name, DeletionTime: stack.deletedAt })),
        }
      case 'cloudformation get-template': {
        const stack = stackOf(value('--stack-name'))
        // CloudFormation has none for a stack whose first change set never ran.
        if (Object.keys(stack.resources).length === 0) return { TemplateBody: '' }
        const resources = Object.entries(stack.resources).map(([id, resource]) => [
          id,
          {
            Type: resource.Type,
            Properties: resource.Properties,
            ...(resource.DeletionPolicy ? { DeletionPolicy: resource.DeletionPolicy } : {}),
          },
        ])
        return { TemplateBody: { Resources: Object.fromEntries(resources) } }
      }
      case 'cloudformation list-stack-resources':
        return {
          StackResourceSummaries: Object.entries(stackOf(value('--stack-name')).resources).map(
            ([id, resource]) => ({
              LogicalResourceId: id,
              PhysicalResourceId: resource.physicalId,
              ResourceType: resource.Type,
            })
          ),
        }
      case 'cloudformation delete-stack': {
        const stack = stackOf(value('--stack-name'))
        if (stack.name.endsWith('Edge') && failures > 0) {
          failures--
          Object.assign(stack, { status: 'DELETE_FAILED', reason: 'WebAcl is in use' })
          return null
        }
        Object.assign(stack, { status: 'DELETE_COMPLETE', deletedAt: new Date(++clock * 1000).toISOString() })
        // A function's versions go with it.
        for (const resource of Object.values(stack.resources))
          if (resource.Type === 'AWS::Lambda::Version') existing.delete(`lambda|${resource.physicalId}`)
        return null
      }
      case 'bedrock-agentcore-control get-agent-runtime':
        return { ...exists('runtime', value('--agent-runtime-id')), status: 'READY' }
      case 'bedrock-agentcore-control delete-agent-runtime':
        return gone('runtime', value('--agent-runtime-id'))
      case 'lambda get-function-configuration':
        return exists('lambda', value('--function-name'))
      case 'lambda delete-function':
        return gone('lambda', value('--function-name'))
      case 'cognito-idp describe-user-pool':
        exists('pool', value('--user-pool-id'))
        return { UserPool: { Id: value('--user-pool-id'), DeletionProtection: 'ACTIVE' } }
      case 'cognito-idp update-user-pool':
        exists('pool', value('--user-pool-id'))
        return null
      case 'cognito-idp delete-user-pool':
        return gone('pool', value('--user-pool-id'))
      case 'dynamodb describe-table':
        exists('table', value('--table-name'))
        return { Table: { TableStatus: 'ACTIVE' } }
      case 'dynamodb update-table':
        exists('table', value('--table-name'))
        return null
      case 'dynamodb wait':
        return null
      case 'dynamodb delete-table':
        return gone('table', value('--table-name'))
      case 's3api get-bucket-location':
        return { ...exists('s3', value('--bucket')), LocationConstraint: at }
      case 's3api list-object-versions': {
        const count = versions.get(value('--bucket')) ?? 0
        return {
          Versions: Array.from({ length: count }, (_, index) => ({
            Key: `k${index}`,
            VersionId: `v${index}`,
          })),
          DeleteMarkers: count ? [{ Key: 'k0', VersionId: 'm0' }] : [],
        }
      }
      case 's3api delete-objects': {
        const request = JSON.parse(readFileSync(value('--delete').slice('file://'.length), 'utf8'))
        assert.ok(request.Objects.length <= 1000, 'one request deletes at most 1000 objects')
        const left = (versions.get(value('--bucket')) ?? 0) + 1 - request.Objects.length
        versions.set(value('--bucket'), Math.max(0, left))
        return null
      }
      case 's3api delete-bucket':
        assert.equal(versions.get(value('--bucket')) ?? 0, 0, 'a bucket loses every version first')
        return gone('s3', value('--bucket'))
      case 'secretsmanager describe-secret':
        return exists('secret', value('--secret-id'))
      case 'secretsmanager delete-secret':
        assert.ok(parts.includes('--force-delete-without-recovery'))
        return gone('secret', value('--secret-id'))
      case 'ecr describe-repositories':
        return exists('ecr', value('--repository-names'))
      case 'ecr delete-repository':
        assert.ok(parts.includes('--force'))
        return gone('ecr', value('--repository-name'))
      case 'logs describe-log-groups': {
        const name = value('--log-group-name-prefix')
        return { logGroups: existing.has(`logs|${name}`) ? [{ logGroupName: name }] : [] }
      }
      case 'logs delete-log-group':
        return gone('logs', value('--log-group-name'))
      case 'iam get-role':
        return exists('iam', value('--role-name'))
      case 'iam list-role-policies':
        return { PolicyNames: ['inline'] }
      case 'iam list-attached-role-policies':
        return { AttachedPolicies: [] }
      case 'iam list-instance-profiles-for-role':
        return { InstanceProfiles: [] }
      case 'iam delete-role-policy':
        return null
      case 'iam delete-role':
        return gone('iam', value('--role-name'))
      default:
        throw new Error(`unexpected call ${parts.join(' ')}`)
    }
  }
  const find = async (...parts) => {
    try {
      return await aws(...parts)
    } catch (error) {
      if (NOT_FOUND.test(error.errors ?? '')) return null
      throw error
    }
  }
  const output = []
  return {
    calls,
    existing,
    stacks,
    output,
    deps: (extra = {}) => ({
      aws,
      find,
      region,
      wait: async () => {},
      write: (line) => output.push(line),
      prompt: async () => assert.fail('the command asked for a confirmation'),
      ...extra,
    }),
    mutations: () =>
      calls.filter(([, operation]) => /^(delete|update|detach|remove|put|create)/.test(operation)),
  }
}

const deletedStacks = (world) =>
  world.stacks.filter((stack) => stack.status === 'DELETE_COMPLETE').map((stack) => stack.name)

test('the removal command deletes one namespace’s stacks in order and keeps their retained data', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a', 'milo'])
  const before = new Set(world.existing)
  const result = await destroy(['--namespace', 'team-a'], world.deps())
  // Platform first: it uses Foundation's exports and Edge's web ACL, which lives in us-east-1.
  assert.deepEqual(
    world.mutations().map((parts) => [parts[1], parts[3].split('/')[1], parts[5]]),
    [
      ['delete-stack', 'TeamAPlatform', 'ap-northeast-1'],
      ['delete-stack', 'TeamAFoundation', 'ap-northeast-1'],
      ['delete-stack', 'TeamAEdge', 'us-east-1'],
    ]
  )
  assert.deepEqual(deletedStacks(world), ['TeamAPlatform', 'TeamAFoundation', 'TeamAEdge'])
  assert.deepEqual(result.removed, [])
  // Only the Lambda versions went, with their functions; every other retained resource is left and listed.
  assert.deepEqual(
    [...before].filter((key) => !world.existing.has(key)).map((key) => key.split(':').at(-2)),
    ['team-a-management-api']
  )
  const listed = world.output.filter((line) => line.startsWith('  ')).join('\n')
  for (const name of [
    'team-a-table',
    'team-a-artifacts',
    'team-a-web',
    'team-a/worker',
    'team-a/data-encryption',
    '/aws/lambda/team-a-management-api',
    'team-a_code-abc',
    'ap-northeast-1_team-a',
    'team-a-omni-access',
    'team-a-code-runtime',
  ])
    assert.ok(listed.includes(name), `lists ${name}`)
  assert.equal(result.left.length, 10)
  assert.doesNotMatch(listed, /\bmilo\b|cdk-staging|aws\/spans/)
  assert.ok(world.output.some((line) => line.includes('--namespace team-a --delete-data')))
})

test('the removal command deletes data only after the namespace is typed again, and changes nothing before', async () => {
  const { destroy } = await import('./destroy.mjs')
  for (const [argv, answer] of [
    [['--namespace', 'team-a', '--delete-data', '--confirm', 'milo'], null],
    [['--namespace', 'team-a', '--delete-data'], 'milo'],
    [['--namespace', 'team-a', '--delete-data'], ''],
    [['--namespace', 'team-a', '--delete-data'], 'team-'],
  ]) {
    const world = await removalAccount(['team-a'])
    const prompts = []
    const prompt = async (question) => {
      prompts.push(question)
      return answer
    }
    await assert.rejects(destroy(argv, world.deps({ prompt })), /not confirmed.*nothing was deleted/)
    assert.deepEqual(world.mutations(), [])
    assert.deepEqual(deletedStacks(world), [])
    // A confirmation given as an option is never asked again.
    assert.equal(prompts.length, answer === null ? 0 : 1)
  }
  // The typed namespace confirms; surrounding whitespace from the terminal does not matter.
  const world = await removalAccount(['team-a'])
  await destroy(['--namespace', 'team-a', '--delete-data'], world.deps({ prompt: async () => 'team-a\n' }))
  assert.deepEqual(deletedStacks(world), ['TeamAPlatform', 'TeamAFoundation', 'TeamAEdge'])
})

test('a confirmed data deletion removes only what the namespace’s stacks recorded, never shared or other installations’ resources', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a', 'milo'])
  const others = [...world.existing].filter((key) => !key.includes('team-a'))
  const result = await destroy(
    ['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'],
    world.deps()
  )
  // What the other namespace, the CDK bootstrap and the Region's shared spans hold is all still there.
  for (const key of others) assert.ok(world.existing.has(key), `${key} stays`)
  assert.deepEqual(deletedStacks(world), ['TeamAPlatform', 'TeamAFoundation', 'TeamAEdge'])
  // The Omni space keeps using its data-access role, so only that one stays.
  assert.deepEqual(
    [...world.existing].filter((key) => key.includes('team-a')),
    ['iam|team-a-omni-access']
  )
  assert.deepEqual(
    result.left.map((resource) => [resource.physicalId, resource.reason]),
    [
      [
        'team-a-omni-access',
        'the CloudWatch Omni space reads telemetry with it, and removal never deletes the space',
      ],
    ]
  )
  const operations = world.mutations().map((parts) => parts.slice(0, 2).join(' '))
  // Deletion protection is turned off just before each protected store is deleted.
  for (const [guard, removal] of [
    ['dynamodb update-table', 'dynamodb delete-table'],
    ['cognito-idp update-user-pool', 'cognito-idp delete-user-pool'],
  ])
    assert.equal(operations.indexOf(guard) + 1, operations.indexOf(removal))
  // The Code Runtime goes before the roles it runs with; stacks go before any data.
  assert.ok(
    operations.indexOf('bedrock-agentcore-control delete-agent-runtime') <
      operations.indexOf('iam delete-role')
  )
  assert.ok(
    operations.lastIndexOf('cloudformation delete-stack') <
      operations.indexOf('bedrock-agentcore-control delete-agent-runtime')
  )
  // Nothing of theirs was even named in a call.
  const theirs = new Set([
    ...others.map((key) => key.slice(key.indexOf('|') + 1)),
    ...world.stacks
      .filter((stack) => !stack.name.startsWith('TeamA'))
      .flatMap((stack) => [stack.id, stack.name]),
  ])
  assert.deepEqual(
    world.calls.filter((parts) => parts.some((part) => theirs.has(part))),
    []
  )
})

test('the removal command refuses a stack of the namespace’s name that is not its Milo installation', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'])
  world.stacks.find((stack) => stack.name === 'TeamAFoundation').resources.ImageBuilder.Properties.Name =
    'someone-elses-builder'
  await assert.rejects(
    destroy(['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'], world.deps()),
    /TeamAFoundation in ap-northeast-1 is not the Milo installation of namespace team-a; nothing was deleted/
  )
  assert.deepEqual(world.mutations(), [])
  const empty = await removalAccount(['milo'])
  await assert.rejects(
    destroy(['--namespace', 'team-a'], empty.deps()),
    /No Milo installation of namespace team-a/
  )
  assert.deepEqual(empty.mutations(), [])
})

test('a stack whose deletion fails stops the removal before any data goes, and a rerun finishes both', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'], { edgeFailures: 1 })
  const argv = ['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a']
  await assert.rejects(
    destroy(argv, world.deps()),
    /TeamAEdge ended DELETE_FAILED: WebAcl is in use; the stacks after it were left in place/
  )
  assert.deepEqual(deletedStacks(world), ['TeamAPlatform', 'TeamAFoundation'])
  assert.deepEqual(
    world.mutations().filter((parts) => parts[1] !== 'delete-stack'),
    []
  )
  const first = world.calls.length
  const result = await destroy(argv, world.deps())
  const rerun = world.calls.slice(first)
  // The rerun reads the deleted stacks from CloudFormation's records and deletes only Edge again.
  assert.deepEqual(
    rerun.filter((parts) => parts[1] === 'delete-stack').map((parts) => parts[3].split('/')[1]),
    ['TeamAEdge']
  )
  assert.ok(result.removed.length > 0)
  assert.deepEqual(
    [...world.existing].filter((key) => key.includes('team-a')),
    ['iam|team-a-omni-access']
  )
})

/** Leave `name` as a deployment does that stopped before the first change set of its new stack ran. */
const unexecuted = (world, name) => {
  const earlier = world.stacks.find((stack) => stack.name === name)
  world.stacks.push({ ...earlier, id: `${earlier.id}-new`, status: 'REVIEW_IN_PROGRESS', resources: {} })
}

test('a removal passes a stack whose first change set never ran, and removes the rest of the installation', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'])
  unexecuted(world, 'TeamAPlatform')
  world.stacks.splice(
    world.stacks.findIndex((stack) => stack.name === 'TeamAPlatform'),
    1
  )
  const result = await destroy(['--namespace', 'team-a'], world.deps())
  assert.deepEqual(result.deleted, ['TeamAFoundation', 'TeamAEdge'])
  assert.deepEqual(deletedStacks(world), ['TeamAFoundation', 'TeamAEdge'])
  assert.ok(
    world.output.some((line) =>
      /^TeamAPlatform in ap-northeast-1 has no resources.*--stack-name TeamAPlatform/.test(line)
    )
  )
})

test('a data deletion finds what a deleted stack retained past one of its name whose change set never ran', async () => {
  const { destroy } = await import('./destroy.mjs')
  const argv = ['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a']
  for (const deleted of [false, true]) {
    const world = await removalAccount(['team-a'])
    await destroy(['--namespace', 'team-a'], world.deps())
    unexecuted(world, 'TeamAFoundation')
    // The operator deleted the empty stack too: it is now the last deleted one of the name.
    if (deleted)
      Object.assign(world.stacks.at(-1), { status: 'DELETE_COMPLETE', deletedAt: '2099-01-01T00:00:00.000Z' })
    const result = await destroy(argv, world.deps())
    assert.ok(result.removed.includes('team-a-table'), `deleted: ${deleted}`)
    assert.deepEqual(
      [...world.existing].filter((key) => key.includes('team-a')),
      ['iam|team-a-omni-access']
    )
  }
})

test('a confirmed data deletion leaves the table an installation adopted and takes the one its stack created', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'], { adopted: 'team-a-restored' })
  const { removed } = await destroy(
    ['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'],
    world.deps()
  )
  assert.ok(removed.includes('team-a-table'))
  assert.ok(!world.existing.has('table|team-a-table'))
  assert.ok(world.existing.has('table|team-a-restored'))
  assert.ok(!world.mutations().some((parts) => parts.includes('team-a-restored')))
})

test('a data deletion after a plain removal still finds what the deleted stacks retained', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'])
  await destroy(['--namespace', 'team-a'], world.deps())
  const kept = [...world.existing].filter((key) => key.includes('team-a'))
  assert.ok(kept.length > 1)
  const first = world.calls.length
  const result = await destroy(
    ['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'],
    world.deps()
  )
  assert.ok(!world.calls.slice(first).some((parts) => parts[1] === 'delete-stack'))
  assert.equal(result.removed.length, kept.length - 1)
  assert.deepEqual(
    [...world.existing].filter((key) => key.includes('team-a')),
    ['iam|team-a-omni-access']
  )
})

test('the removal command takes a valid namespace and a confirmation only with --delete-data', async () => {
  const { parseRemovalArguments, removalStacks } = await import('./destroy/rules.mjs')
  assert.deepEqual(parseRemovalArguments([]), { namespace: 'milo', deleteData: false, confirm: '' })
  assert.deepEqual(parseRemovalArguments(['--delete-data', '--namespace', 'team-a', '--confirm', 'team-a']), {
    namespace: 'team-a',
    deleteData: true,
    confirm: 'team-a',
  })
  for (const bad of [
    ['--namespace', 'Team'],
    ['--namespace', 'team-'],
    ['--namespace'],
    ['--namespace', '--delete-data'],
    ['--confirm', 'milo'],
    ['--force'],
  ])
    assert.throws(() => parseRemovalArguments(bad), undefined, bad.join(' '))
  // The default namespace's stacks keep their names; nothing else is ever a removal target.
  assert.deepEqual(
    removalStacks('milo', 'eu-west-1').map((stack) => [stack.name, stack.region]),
    [
      ['MiloPlatform', 'eu-west-1'],
      ['MiloFoundation', 'eu-west-1'],
      ['MiloEdge', 'us-east-1'],
    ]
  )
})

test('the removal command leaves the shared Edge stack alone when the Region has none of the namespace’s stacks', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'])
  await assert.rejects(
    destroy(['--namespace', 'team-a'], world.deps({ region: 'eu-west-1' })),
    /no Platform or Foundation stack in eu-west-1.*Edge stack is left as it is, and nothing was deleted/
  )
  assert.deepEqual(world.mutations(), [])
})

test('a confirmed data deletion empties a bucket of more than 1000 versions in requests of at most 1000', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'], { bucketVersions: 1000 })
  await destroy(['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'], world.deps())
  const requests = world.calls.filter(([, operation]) => operation === 'delete-objects')
  assert.ok(requests.length > world.calls.filter(([, operation]) => operation === 'delete-bucket').length)
  assert.ok(!world.existing.has('s3|team-a-artifacts'))
})

test('a confirmed data deletion also removes what an earlier, rolled-back stack of the namespace retained', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'])
  const current = world.stacks.find((stack) => stack.name === 'TeamAPlatform')
  const [poolId] = Object.entries(current.resources).find(
    ([, resource]) => resource.Type === 'AWS::Cognito::UserPool'
  )
  // A first create that rolled back: its user pool stayed behind under another id, then the stack was recreated.
  const earlier = structuredClone(current)
  earlier.id = `${current.id}-earlier`
  earlier.status = 'DELETE_COMPLETE'
  earlier.deletedAt = '2026-12-01T00:00:00Z'
  earlier.resources[poolId].physicalId = 'ap-northeast-1_orphan'
  world.stacks.push(earlier)
  world.existing.add('pool|ap-northeast-1_orphan')
  await destroy(['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'], world.deps())
  assert.ok(!world.existing.has('pool|ap-northeast-1_orphan'), 'the earlier record’s user pool is deleted')
  assert.ok(world.existing.has('logs|aws/spans'))
})

test('a data deletion the credentials refuse for one resource still deletes the rest and ends as failed', async () => {
  const { destroy } = await import('./destroy.mjs')
  const world = await removalAccount(['team-a'])
  const deps = world.deps()
  const aws = async (...parts) => {
    if (parts[0] === 'iam' && parts[1] === 'delete-role')
      throw Object.assign(new Error('aws failed'), { errors: 'An error occurred (AccessDenied)' })
    return deps.aws(...parts)
  }
  await assert.rejects(
    destroy(['--namespace', 'team-a', '--delete-data', '--confirm', 'team-a'], { ...deps, aws }),
    /could not be deleted with these credentials/
  )
  assert.ok(!world.existing.has('s3|team-a-artifacts'), 'the other retained resources still go')
  assert.ok(world.output.some((line) => line.includes('AWS::IAM::Role') && line.includes('refused')))
})

const STUB_API = 'fn main() {\n    println!("api {}", std::env::args().count() * 3);\n}\n'

/**
 * A source context of `revision` like a commit's: a workspace whose packages hold every released command, with no
 * crate from elsewhere, and whose `api` is `api`.
 */
async function serverContext(name, api = STUB_API) {
  const { COMMANDS, PACKAGES } = await import('./build-server.mjs')
  const crates = Map.groupBy(Object.values(COMMANDS).flat(), (command) => PACKAGES[command])
  const files = {
    'server/Cargo.toml': '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n',
    // Where rustup finds the compiler, as in a commit.
    'server/rust-toolchain.toml': readFileSync(join(ROOT, 'server/rust-toolchain.toml'), 'utf8'),
    'server/Cargo.lock': `version = 4\n${[...crates.keys()]
      .sort()
      .map((crate) => `\n[[package]]\nname = "${crate}"\nversion = "0.1.0"\n`)
      .join('')}`,
  }
  for (const [crate, commands] of crates) {
    const directory = `server/crates/${crate.replace('milo-', '')}`
    files[`${directory}/Cargo.toml`] =
      `[package]\nname = "${crate}"\nversion = "0.1.0"\nedition = "2024"\n` +
      commands.map((bin) => `\n[[bin]]\nname = "${bin}"\npath = "src/bin/${bin}.rs"\n`).join('')
    for (const bin of commands)
      files[`${directory}/src/bin/${bin}.rs`] =
        bin === 'api' ? api : `fn main() {\n    println!("${bin}");\n}\n`
  }
  const workspace = join(root, `${name}-workspace`)
  for (const [file, content] of Object.entries(files)) put(join(workspace, file), content)
  const git = (args) =>
    args[0] === 'rev-parse' ? revision : args[0] === 'status' ? '' : Object.keys(files).join('\0') + '\0'
  const context = join(root, `${name}-context`)
  prepareContext(workspace, context, revision, git)
  return context
}

/** Run `operation` with the environment variables `values` set. */
function withEnvironment(values, operation) {
  const before = Object.fromEntries(Object.keys(values).map((key) => [key, process.env[key]]))
  Object.assign(process.env, values)
  try {
    return operation()
  } finally {
    for (const [key, value] of Object.entries(before))
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
  }
}

/** An AArch64 ELF executable of nothing but its headers, one program header of each type in `types`. */
function elf(types, { machine = 183, count = types.length } = {}) {
  const bytes = Buffer.alloc(64 + 56 * types.length)
  bytes.set([0x7f, 0x45, 0x4c, 0x46, 2, 1])
  bytes.writeUInt16LE(machine, 18)
  bytes.writeBigUInt64LE(64n, 32)
  bytes.writeUInt16LE(56, 54)
  bytes.writeUInt16LE(count, 56)
  types.forEach((type, index) => bytes.writeUInt32LE(type, 64 + 56 * index))
  return bytes
}

/** The entries of a zip's central directory: name, method, MS-DOS time and date, Unix mode and stored size. */
function zipEntries(zip) {
  const end = zip.length - 22
  assert.equal(zip.readUInt32LE(end), 0x06054b50)
  const entries = []
  let at = zip.readUInt32LE(end + 16)
  for (let index = 0; index < zip.readUInt16LE(end + 10); index++) {
    assert.equal(zip.readUInt32LE(at), 0x02014b50)
    const length = zip.readUInt16LE(at + 28)
    entries.push({
      name: zip.subarray(at + 46, at + 46 + length).toString(),
      method: zip.readUInt16LE(at + 10),
      time: zip.readUInt16LE(at + 12),
      date: zip.readUInt16LE(at + 14),
      mode: zip.readUInt32LE(at + 38) >>> 16,
      size: zip.readUInt32LE(at + 24),
    })
    at += 46 + length + zip.readUInt16LE(at + 30) + zip.readUInt16LE(at + 32)
  }
  return entries
}

test('an executable is released only when it is a static one for linux/arm64', async () => {
  const { isStaticArm64Elf } = await import('./build-server.mjs')
  const [load, interpreter] = [1, 3]
  assert.equal(isStaticArm64Elf(elf([load, load])), true)
  for (const [what, bytes] of [
    ['a dynamic executable, which names an interpreter', elf([load, interpreter])],
    ['one for x86-64', elf([load], { machine: 62 })],
    ['one whose headers end behind the file', elf([load], { count: 2 })],
    ['one that loads nothing', elf([])],
    ['a script', Buffer.from('#!/bin/sh\n'.padEnd(100))],
    ['an empty file', Buffer.alloc(0)],
  ])
    assert.equal(isStaticArm64Elf(bytes), false, what)
})

test('a release takes each crate from crates.io by its digest, and no changed one from the cache', async () => {
  const { verifyCrates } = await import('./build-server.mjs')
  const registry = join(root, 'registry')
  const file = join(registry, 'cache/index.crates.io-1/ring-0.17.14.crate')
  const entry = (source, checksum) =>
    'version = 4\n\n[[package]]\nname = "milo-api"\nversion = "0.1.0"\ndependencies = [\n "ring",\n]\n' +
    `\n[[package]]\nname = "ring"\nversion = "0.17.14"\nsource = "${source}"\n` +
    (checksum ? `checksum = "${checksum}"\n` : '')
  const cratesIo = 'registry+https://github.com/rust-lang/crates.io-index'
  const lock = entry(cratesIo, hash('crate'))
  // Nothing is cached on a fresh builder; cargo checks what it downloads.
  verifyCrates(lock, registry)
  put(file, 'crate')
  verifyCrates(lock, registry)
  put(file, 'other')
  assert.throws(() => verifyCrates(lock, registry), /Changed crate in the cache: .*ring-0\.17\.14\.crate/)
  for (const [source, checksum] of [
    ['git+https://github.com/briansmith/ring#abc', undefined],
    ['registry+https://crates.example.com/index', hash('crate')],
    [cratesIo, undefined],
  ])
    assert.throws(() => verifyCrates(entry(source, checksum), registry), /Not a crate of crates\.io/)
})

test('a release builds its executables once, and two builds of one commit are the same bytes whatever else they ship', async () => {
  const { buildExecutables, verifyExecutables } = await import('./build-server.mjs')
  // Two contexts of the same commit in different directories, the second built with another, empty cargo home, as
  // on a fresh builder host, and the first with every component, the second with a zip alone. The settings and the
  // configuration file of the second machine would change the program, and do not.
  const home = join(root, 'cargo-home')
  put(
    join(root, 'other-machine/.cargo/config.toml'),
    '[build]\nrustflags = ["-Clink-arg=--build-id=sha1"]\n[profile.release]\noverflow-checks = true\n'
  )
  put(join(home, 'config.toml'), '[profile.release]\nstrip = "none"\n')
  const settings = { CARGO_HOME: home, RUSTFLAGS: '-Copt-level=1', CARGO_PROFILE_RELEASE_PANIC: 'abort' }
  const contexts = [await serverContext('server-a'), await serverContext('other-machine/server-b')]
  const [all, one] = [
    [{}, ['api', 'worker', 'runtime']],
    [settings, ['api']],
  ].map(([environment, components], index) => {
    const context = contexts[index]
    const out = join(root, `server-${index}-executables`)
    const manifest = withEnvironment(environment, () =>
      buildExecutables({ context, revision, components, out })
    )
    return { context, out, manifest }
  })
  assert.deepEqual(
    all.manifest.files.map((file) => file.path),
    ['api', 'conductor-step', 'dispatcher', 'runtime', 'runtime-worker']
  )
  assert.deepEqual(
    one.manifest.files.map((file) => file.path),
    ['api']
  )
  assert.deepEqual(
    one.manifest.files[0],
    all.manifest.files.find((file) => file.path === 'api')
  )
  assert.ok(readFileSync(join(one.out, 'api')).equals(readFileSync(join(all.out, 'api'))))
  assert.deepEqual(
    [all.manifest.rust, all.manifest.platform, all.manifest.sourceCommit],
    [RUST_VERSION, 'linux/arm64', revision]
  )
  for (const file of all.manifest.files) {
    const bytes = readFileSync(join(all.out, file.path))
    assert.equal(hash(bytes), file.sha256)
    // An AArch64 ELF executable, whatever this machine is, that names no path of it.
    assert.equal(bytes.subarray(1, 4).toString(), 'ELF')
    assert.equal(bytes.readUInt16LE(18), 183)
    for (const path of [root, home, homedir()])
      assert.equal(bytes.includes(path), false, `${file.path}: ${path}`)
  }
  // The compile left nothing in the context and nothing beside the executables.
  const source = verifyContext(all.context)
  assert.deepEqual(
    readdirSync(root).filter((name) => name.includes('executables-build')),
    []
  )
  // A zip or an image takes executables only of its own context, unchanged, with every command it needs.
  assert.equal(verifyExecutables(all.out, source, ['dispatcher']).sourceCommit, revision)
  assert.throws(() => verifyExecutables(one.out, source, ['dispatcher']), /Missing executable: dispatcher/)
  assert.throws(
    () => verifyExecutables(all.out, { ...source, sourceTreeSha256: '0'.repeat(64) }, ['api']),
    /not built from this context/
  )
  put(join(one.out, 'extra'), 'x')
  assert.throws(
    () => verifyExecutables(one.out, verifyContext(one.context), ['api']),
    /Unexpected executable/
  )
  rmSync(join(one.out, 'extra'))
  put(join(one.out, 'api'), 'changed')
  assert.throws(
    () => verifyExecutables(one.out, verifyContext(one.context), ['api']),
    /Changed executable: api/
  )
  // A changed context, another revision, an existing output, another compiler or none, a crate changed in the
  // cache, a source that does not compile or an unknown component builds nothing.
  const refused = (settings) =>
    buildExecutables({
      context: all.context,
      revision,
      components: ['api'],
      out: join(root, 'refused'),
      ...settings,
    })
  const other = join(root, 'other-toolchain')
  put(join(other, 'rustc'), '#!/bin/sh\necho "rustc 1.99.1 (abc 2026-01-01)"\n')
  chmodSync(join(other, 'rustc'), 0o755)
  assert.throws(
    () => refused({ toolchain: other }),
    new RegExp(`built with rustc ${RegExp.escape(RUST_VERSION)} .*; this rustc is 1\\.99\\.1`)
  )
  assert.throws(() => refused({ toolchain: join(root, 'no-toolchain') }), /this rustc is missing/)
  assert.throws(() => refused({ revision: 'c'.repeat(40) }), /does not match the prepared source/)
  assert.throws(() => refused({ components: ['web'] }), /Choose components/)
  assert.throws(() => refused({ out: all.out }), /Output already exists/)
  const broken = await serverContext('server-broken', 'fn main() { missing() }\n')
  assert.throws(() => refused({ context: broken }), /cargo build/)
  put(join(all.context, 'server/crates/api/src/bin/api.rs'), 'fn main() {}\n')
  assert.throws(() => refused({}), /Changed context input/)
  assert.deepEqual(
    readdirSync(root).filter((name) => name.startsWith('refused')),
    []
  )
}, 600_000)

test('a Lambda zip holds the commit’s linux/arm64 bootstrap from the release executables and two builds of one commit are the same bytes', async () => {
  const { buildExecutables } = await import('./build-server.mjs')
  const { buildZip } = await import('./build-zip.mjs')
  // Two contexts of the same commit in different directories.
  const contexts = { 'zip-a': await serverContext('zip-a'), 'zip-b': await serverContext('zip-b') }
  const builds = Object.entries(contexts).map(([name, context]) => {
    const executables = join(root, `${name}-executables`)
    buildExecutables({ context, revision, components: ['api'], out: executables })
    const out = join(root, `${name}.zip`)
    const proof = join(root, `${name}.json`)
    const result = buildZip({ context, executables, component: 'api', revision, out, proof })
    assert.deepEqual(json(proof), result)
    return { context, executables, out, proof, result, bytes: readFileSync(out) }
  })
  const [first, second] = builds
  assert.ok(first.bytes.equals(second.bytes), 'two builds of one commit differ')
  assert.deepEqual(first.result, second.result)
  // The zip's bootstrap is the release executable itself.
  assert.equal(first.result.bootstrapSha256, hash(readFileSync(join(first.executables, 'api'))))
  // One stored, executable `bootstrap` with no build time, and the digest Lambda and S3 report for it.
  assert.deepEqual(
    zipEntries(first.bytes).map(({ size: _size, ...entry }) => entry),
    [{ name: 'bootstrap', method: 0, time: 0, date: 33, mode: 0o100755 }]
  )
  assert.equal(first.result.sha256, hash(first.bytes))
  assert.equal(first.result.codeSha256, Buffer.from(first.result.sha256, 'hex').toString('base64'))
  assert.match(first.result.codeSha256, /^[A-Za-z0-9+/]{43}=$/)
  assert.equal(first.result.bytes, first.bytes.length)
  assert.deepEqual(
    [first.result.platform, first.result.runtime, first.result.rust, first.result.sourceCommit],
    ['linux/arm64', 'provided.al2023', RUST_VERSION, revision]
  )
  // A changed context, another revision, an existing output, executables of another context or a component
  // that is not a zip packs nothing.
  const pack = (settings) =>
    buildZip({
      ...second,
      component: 'api',
      revision,
      out: join(root, 'x.zip'),
      proof: join(root, 'x.json'),
      ...settings,
    })
  assert.throws(() => pack({ revision: 'c'.repeat(40) }), /does not match the prepared source/)
  assert.throws(() => pack({ out: second.out }), /EEXIST/)
  assert.throws(() => pack({ component: 'worker' }), /Choose api/)
  const other = await serverContext('zip-c', STUB_API.replace('api {}', 'other {}'))
  assert.throws(() => pack({ context: other }), /not built from this context/)
  put(join(first.context, 'server/crates/api/src/bin/api.rs'), 'fn main() {}\n')
  assert.throws(
    () => pack({ context: first.context, executables: first.executables }),
    /Changed context input/
  )
  assert.equal(existsSync(join(root, 'x.zip')), false)
}, 600_000)

test('the builder builds with the Rust release the executables require, and a developer’s settings change nothing', async () => {
  const { COMMANDS, LOCAL_APP_COMMANDS, PACKAGES, cargoEnvironment } = await import('./build-server.mjs')
  const { ZIPS } = await import('./build-zip.mjs')
  const { CHECK_TOOLCHAINS, TOOLCHAINS } = await import('../../packages/infra/src/toolchains.ts')
  const workspace = readFileSync(join(ROOT, 'server/Cargo.toml'), 'utf8')
  assert.deepEqual([TOOLCHAINS.rust.version, CHECK_TOOLCHAINS.rust.version], [RUST_VERSION, RUST_VERSION])
  const [, oldest] = /^rust-version = "(.+)"$/m.exec(workspace)
  assert.ok(`${RUST_VERSION}.`.startsWith(`${oldest}.`), oldest)
  const { engines, packageManager } = JSON.parse(
    readFileSync(new URL('../../package.json', import.meta.url), 'utf8')
  )
  assert.deepEqual([engines.bun, packageManager], [TOOLCHAINS.bun.version, `bun@${TOOLCHAINS.bun.version}`])
  // The Code Runtime image runs Milo's scripts on the same Bun.
  const image = readFileSync(join(ROOT, 'packages/runner/AgentCore.Dockerfile'), 'utf8')
  for (const { url, sha256 } of TOOLCHAINS.bun.archives)
    assert.ok(image.includes(url) && image.includes(sha256))
  assert.deepEqual(Object.keys(ZIPS), Object.keys(LAMBDA_PACKAGES))
  // Every command, a release's, a local image's or the one the contract tests ask, has a package.
  assert.deepEqual(
    Object.keys(PACKAGES).sort(),
    [...new Set([...Object.values(COMMANDS).flat(), ...LOCAL_APP_COMMANDS, 'contract-check'])].sort()
  )
  // A developer's own settings cannot change what is built, and no credential reaches the code crates run while
  // they build; where crates are and how to reach them may differ.
  const kept = {
    PATH: '/bin',
    HOME: '/home/milo',
    CARGO_HOME: '/cache/cargo',
    CARGO_BUILD_JOBS: '4',
    CARGO_HTTP_CAINFO: '/etc/ca.pem',
    HTTPS_PROXY: 'http://proxy.example',
    no_proxy: 'localhost',
  }
  const environment = cargoEnvironment({
    ...kept,
    AWS_CONTAINER_CREDENTIALS_RELATIVE_URI: '/v2/credentials',
    CARGO_REGISTRY_TOKEN: 'token',
    CARGO_PROFILE_RELEASE_OPT_LEVEL: '0',
    CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS: 'true',
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS: '-Ctarget-cpu=native',
    CARGO_TARGET_DIR: '/elsewhere',
    CC: 'other-cc',
    CFLAGS: '-O0',
    RUSTC_BOOTSTRAP: '1',
    RUSTC_WRAPPER: 'sccache',
    RUSTFLAGS: '-Ctarget-cpu=native',
    RUSTUP_TOOLCHAIN: 'nightly',
  })
  // As many compile jobs as the machine has processors, but none without 3 GiB of memory.
  const jobs = Number(cargoEnvironment({}).CARGO_BUILD_JOBS)
  assert.ok(jobs >= 1 && jobs <= availableParallelism(), `${jobs}`)
  assert.ok(jobs === 1 || jobs * 3 * 2 ** 30 <= totalmem(), `${jobs}`)
  const { CARGO_ENCODED_RUSTFLAGS, CARGO_INCREMENTAL, RUSTC_WRAPPER, RUSTC_WORKSPACE_WRAPPER, ...rest } =
    environment
  assert.deepEqual(
    [CARGO_ENCODED_RUSTFLAGS, CARGO_INCREMENTAL, RUSTC_WRAPPER, RUSTC_WORKSPACE_WRAPPER],
    ['', '0', '', '']
  )
  // The profile is the workspace's own: every value of it, and the defaults a configuration file could change.
  const profile = /^\[profile\.release\]\n((?:[a-z-]+ = .+\n)+)/m.exec(workspace)[1]
  assert.deepEqual(rest, {
    ...kept,
    CARGO_PROFILE_RELEASE_DEBUG: 'false',
    CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS: 'false',
    CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS: 'false',
    ...Object.fromEntries(
      [...profile.matchAll(/^([a-z-]+) = "?([^"\n]+)"?$/gm)].map(([, key, value]) => [
        `CARGO_PROFILE_RELEASE_${key.toUpperCase().replaceAll('-', '_')}`,
        value,
      ])
    ),
  })
})

test('a release pins each Lambda zip by the digest S3 checked, and only changed zips go to the builder', async () => {
  const { packageDigests } = await import('./deploy/packages.mjs')
  const { builderVariables } = await import('./deploy/images.mjs')
  const { platformParameters, templateParameters } = await import('./deploy/rules.mjs')
  const commit = 'd'.repeat(40)
  const stepsCommit = 'e'.repeat(40)
  const digest = `${'Q'.repeat(42)}w=`
  const plan = {
    parameters: {
      WorkerSourceCommit: revision,
      ApiSourceCommit: commit,
      DeployStepsSourceCommit: stepsCommit,
    },
  }
  const calls = []
  const find = async (...parts) => {
    calls.push(parts)
    return { ChecksumSHA256: digest }
  }
  const code = await packageDigests({ find, bucket: 'builds', region, plan })
  // Each zip by the commit the plan pins it at.
  assert.deepEqual(code, { ApiCodeSha256: digest, DeployStepsCodeSha256: digest })
  const head = (key) => [
    's3api',
    'head-object',
    '--bucket',
    'builds',
    '--key',
    key,
    '--checksum-mode',
    'ENABLED',
    '--region',
    region,
  ]
  assert.deepEqual(calls, [head(`lambda/api/${commit}.zip`), head(`lambda/deploy-steps/${stepsCommit}.zip`)])
  // A missing zip, or one stored without its SHA-256, stops the release.
  for (const answer of [null, {}, { ChecksumSHA256: 'abc' }])
    await assert.rejects(
      packageDigests({ find: async () => answer, bucket: 'builds', region, plan }),
      /has no SHA-256 .*Platform was not changed/
    )
  // One that could not be read is not reported as missing.
  const denied = async () => {
    throw new Error('AccessDenied')
  }
  await assert.rejects(packageDigests({ find: denied, bucket: 'builds', region, plan }), /AccessDenied/)
  // The digest is a Platform parameter, so a new zip publishes a new version even with nothing else changed.
  const webAcl = 'arn:aws:wafv2:us-east-1:123456789012:global/webacl/milo-cloudfront/0123abcd'
  const pinned = platformParameters({ plan, code, webAcl, deployed: null })
  assert.equal(pinned.ApiCodeSha256, digest)
  const moved = platformParameters({
    plan,
    code: { ...code, ApiCodeSha256: `${'R'.repeat(42)}w=` },
    webAcl,
    deployed: pinned,
  })
  assert.notEqual(moved.DeploymentDigest, pinned.DeploymentDigest)
  // An unchanged zip keeps its deployed digest.
  assert.equal(platformParameters({ plan, webAcl, deployed: pinned }).ApiCodeSha256, digest)
  // A parameter an earlier deployment set that the template no longer declares is not passed: CloudFormation
  // would refuse the change set.
  const declared = templateParameters({
    Parameters: Object.fromEntries(
      [...Object.keys(pinned), 'BootstrapVersion'].map((key) => [key, { Type: 'String' }])
    ),
  })
  assert.equal(declared.has('BootstrapVersion'), false)
  const earlier = { ...pinned, RetiredSourceCommit: 'a'.repeat(40) }
  const updated = platformParameters({ plan, code, webAcl, deployed: earlier, declared })
  assert.equal(updated.RetiredSourceCommit, undefined)
  assert.deepEqual(updated, pinned)
  assert.equal(
    platformParameters({ plan, code, webAcl, deployed: earlier }).RetiredSourceCommit,
    'a'.repeat(40)
  )
  assert.deepEqual(builderVariables({ revision, images: [], zips: ['api'] }), [
    `name=MILO_REVISION,value=${revision},type=PLAINTEXT`,
    'name=MILO_ZIPS,value=api,type=PLAINTEXT',
  ])
  assert.deepEqual(builderVariables({ revision, images: ['worker', 'runtime'], zips: [] }), [
    `name=MILO_REVISION,value=${revision},type=PLAINTEXT`,
    'name=MILO_COMPONENTS,value=worker runtime,type=PLAINTEXT',
  ])
})

/**
 * A CI deployment against recorded AWS and CDK calls; `stack` is the deployed MiloCi stack, or null, and
 * `environment` answers the read of the account's CDK environment.
 */
async function ciDeployment({
  argv,
  repositoryExists,
  stack = null,
  unreadable = false,
  environment = async () => ({ Stacks: [{}] }),
}) {
  const { ciDeploy } = await import('./ci-deploy.mjs')
  const calls = []
  let deployed = stack
  const aws = async (...parts) => {
    calls.push(['aws', ...parts])
    const [service, action] = parts
    if (service === 'sts') return { Account: account }
    if (action === 'describe-stacks') {
      if (!deployed) throw new Error('Stack with id MiloCi does not exist')
      return { Stacks: [deployed] }
    }
    if (action === 'describe-change-set') return { Status: 'CREATE_COMPLETE', Changes: [] }
    if (action === 'get-template') return { TemplateBody: { Resources: {} } }
    if (action === 'execute-change-set') {
      deployed = {
        StackStatus: 'UPDATE_COMPLETE',
        Parameters: Object.entries(calls.cdkParameters).map(([ParameterKey, ParameterValue]) => ({
          ParameterKey,
          ParameterValue,
        })),
        Outputs: [{ OutputKey: 'ProjectName', OutputValue: 'MiloCi-Verify' }],
      }
      return {}
    }
    throw new Error(`unexpected aws ${parts.join(' ')}`)
  }
  const find = async (...parts) => {
    calls.push(['find', ...parts])
    if (parts.includes('CDKToolkit')) return environment()
    if (parts[1] === 'describe-stacks') {
      if (unreadable) throw new Error('Unable to reach CloudFormation')
      return deployed && { Stacks: [deployed] }
    }
    assert.deepEqual(parts.slice(0, 2), ['codecommit', 'get-repository'])
    return repositoryExists ? { repositoryMetadata: {} } : null
  }
  const run = async (program, args) => {
    calls.push([program, ...args])
    if (program === 'git') return revision + '\n'
    const deploy = args.indexOf('deploy')
    if (program === 'bun' && deploy > 0)
      calls.cdkParameters = Object.fromEntries(
        args.flatMap((value, index) => (args[index - 1] === '--parameters' ? [value.split('=')] : []))
      )
    return ''
  }
  const output = []
  const result = await ciDeploy(argv, {
    run,
    clients: () => ({ aws, find }),
    write: (text) => output.push(text),
    wait: async () => {},
    env: { AWS_REGION: region },
  }).catch((error) => error)
  return { result, calls, output: output.join(''), parameters: calls.cdkParameters }
}
const ciStack = (parameters) => ({
  StackStatus: 'UPDATE_COMPLETE',
  Parameters: Object.entries(parameters).map(([ParameterKey, ParameterValue]) => ({
    ParameterKey,
    ParameterValue,
  })),
  Outputs: [],
})

test('the CI deployment takes exactly one valid CodeCommit repository name', async () => {
  const { parseCiArguments } = await import('./ci-deploy.mjs')
  assert.deepEqual(parseCiArguments(['--repository', 'milo']), { repository: 'milo' })
  assert.deepEqual(parseCiArguments(['--repository', 'Milo_src.v-2']), { repository: 'Milo_src.v-2' })
  for (const argv of [
    [],
    ['--repository'],
    ['--repository', ''],
    ['--repo', 'milo'],
    ['--repository', 'milo', '--repository', 'other'],
    ['--repository', 'milo', '--region', 'us-east-1'],
    ['--repository', 'milo.git'],
    ['--repository', 'milo/src'],
    ['--repository', 'milo src'],
    ['--repository', 'a'.repeat(101)],
  ])
    assert.throws(() => parseCiArguments(argv), /--repository/, JSON.stringify(argv))
})

test('the CI stack adopts an existing repository, creates a missing one and keeps the one it created', async () => {
  const { repositoryCreation } = await import('./ci-deploy.mjs')
  const created = { RepositoryName: 'milo', CreateRepository: 'true' }
  const adopted = { RepositoryName: 'milo', CreateRepository: 'false' }
  assert.equal(repositoryCreation({ repository: 'milo', deployed: null, exists: true }), 'false')
  assert.equal(repositoryCreation({ repository: 'milo', deployed: null, exists: false }), 'true')
  // The repository the stack created exists now, and stays the stack's.
  assert.equal(repositoryCreation({ repository: 'milo', deployed: created, exists: true }), 'true')
  // An adopted repository is never taken over; an adopted stack may move to another repository.
  assert.equal(repositoryCreation({ repository: 'milo', deployed: adopted, exists: true }), 'false')
  assert.equal(repositoryCreation({ repository: 'other', deployed: adopted, exists: true }), 'false')
  assert.equal(repositoryCreation({ repository: 'other', deployed: adopted, exists: false }), 'true')
  // A stack that created its repository cannot move: CloudFormation would rename or detach it.
  for (const exists of [true, false])
    assert.throws(
      () => repositoryCreation({ repository: 'other', deployed: created, exists }),
      /created and holds repository milo/
    )
})

test('the CI deployment checks the repository read-only and passes the decision to the stack', async () => {
  for (const [exists, expected] of [
    [true, 'false'],
    [false, 'true'],
  ]) {
    const { result, calls, parameters, output } = await ciDeployment({
      argv: ['--repository', 'milo-source'],
      repositoryExists: exists,
    })
    assert.ok(!(result instanceof Error), result?.message)
    assert.deepEqual(parameters, { RepositoryName: 'milo-source', CreateRepository: expected })
    assert.deepEqual(
      calls.find((call) => call[0] === 'find' && call[1] === 'codecommit'),
      ['find', 'codecommit', 'get-repository', '--repository-name', 'milo-source', '--region', region]
    )
    // No AWS call but the change set's own writes changes anything; the repository is never written to.
    const writes = calls
      .filter((call) => call[0] === 'aws' || call[0] === 'find')
      .filter((call) => !/^(get|describe|list)-/.test(call[2]) && call[1] !== 'sts')
    assert.deepEqual(
      writes.map((call) => call.slice(1, 3)),
      [['cloudformation', 'execute-change-set']]
    )
    assert.ok(!calls.some((call) => call.includes('codecommit') && call[2] !== 'get-repository'))
    // The CI assembly, synthesized by its own app, deploys as MiloCi through a change set.
    const synth = calls.findIndex((call) => call.join(' ') === 'bun --bun run --cwd packages/infra synth:ci')
    const deploy = calls.findIndex((call) => call[0] === 'bun' && call.includes('deploy'))
    assert.ok(synth >= 0 && synth < deploy)
    const cdk = calls[deploy]
    assert.deepEqual(cdk.slice(cdk.indexOf('deploy'), cdk.indexOf('deploy') + 6), [
      'deploy',
      'MiloCi',
      '--app',
      'cdk.out.ci',
      '-e',
      '--no-execute',
    ])
    assert.ok(!calls.some((call) => call.includes('bootstrap')))
    assert.match(output, exists ? /exists, used as it is/ : /created by the stack/)
  }
})

test('the CI deployment keeps the repository it created and refuses to move it before deploying', async () => {
  const kept = await ciDeployment({
    argv: ['--repository', 'milo'],
    repositoryExists: true,
    stack: ciStack({ RepositoryName: 'milo', CreateRepository: 'true' }),
  })
  assert.deepEqual(kept.parameters, { RepositoryName: 'milo', CreateRepository: 'true' })
  const moved = await ciDeployment({
    argv: ['--repository', 'other'],
    repositoryExists: false,
    stack: ciStack({ RepositoryName: 'milo', CreateRepository: 'true' }),
  })
  assert.match(moved.result.message, /created and holds repository milo/)
  assert.ok(!moved.calls.some((call) => call[0] === 'bun'))
  // An invalid name stops the command before any call.
  const invalid = await ciDeployment({ argv: ['--repository', 'milo.git'], repositoryExists: false })
  assert.match(invalid.result.message, /--repository/)
  assert.deepEqual(invalid.calls, [])
})

test('a CI deployment that cannot read its stack stops before it decides who owns the repository', async () => {
  const { result, calls } = await ciDeployment({
    argv: ['--repository', 'milo'],
    repositoryExists: true,
    stack: ciStack({ RepositoryName: 'milo', CreateRepository: 'true' }),
    unreadable: true,
  })
  assert.match(result.message, /CloudFormation/)
  assert.ok(!calls.some((call) => call[0] === 'bun'))
})

test('a CI repository is data: the deployment refuses to replace it and detaches a retained one', async () => {
  const { dataLosses } = await import('./deploy/rules.mjs')
  const change = (Action, Replacement) => ({
    ResourceChange: {
      Action,
      LogicalResourceId: 'Repository',
      ResourceType: 'AWS::CodeCommit::Repository',
      Replacement,
    },
  })
  assert.deepEqual(dataLosses([change('Modify', 'True')], { deployedRetained: new Set(['Repository']) }), [
    'Modify Repository (AWS::CodeCommit::Repository)',
  ])
  assert.deepEqual(dataLosses([change('Remove')], { deployedRetained: new Set(['Repository']) }), [])
})

test('a read of something gone is null for every missing-resource answer the deploy reads', async () => {
  const { NOT_FOUND } = await import('./deploy/shell.mjs')
  for (const answer of [
    'An error occurred (ResourceNotFoundException) when calling the GetFunction operation',
    'An error occurred (NoSuchBucket) when calling the HeadBucket operation',
    'An error occurred (ValidationError) when calling the DescribeStacks operation: Stack with id X does not exist',
    'An error occurred (RepositoryDoesNotExistException) when calling the GetRepository operation: milo for 1',
    'An error occurred (404) when calling the HeadObject operation: Not Found',
  ])
    assert.ok(NOT_FOUND.test(answer), answer)
  for (const answer of [
    'An error occurred (AccessDeniedException) when calling the GetRepository operation',
    'An error occurred (403) when calling the HeadObject operation: Forbidden',
  ])
    assert.ok(!NOT_FOUND.test(answer), answer)
})

test('a retried release keeps the images already published under its commit and builds only the others', async () => {
  const { unpublishedImages } = await import('./deploy/images.mjs')
  const revision = 'c'.repeat(40)
  const foundation = {
    workerRepositoryUri: '123456789012.dkr.ecr.ap-northeast-1.amazonaws.com/milo/worker',
    runtimeRepositoryUri: '123456789012.dkr.ecr.ap-northeast-1.amazonaws.com/milo/runtime',
  }
  const asked = []
  const find = async (...parts) => {
    asked.push(parts)
    const repository = parts[parts.indexOf('--repository-name') + 1]
    // The worker was pushed by an earlier attempt; the runtime was not (AWS answers ImageNotFoundException).
    return repository === 'milo/worker' ? { imageDetails: [{ imageTags: [revision] }] } : null
  }
  const images = ['worker', 'runtime']
  assert.deepEqual(
    await unpublishedImages({ find, foundation, region: 'ap-northeast-1', revision, images }),
    ['runtime']
  )
  assert.deepEqual(
    asked.map((parts) => [parts[parts.indexOf('--repository-name') + 1], parts.at(-1)]),
    [
      ['milo/worker', `imageTag=${revision}`],
      ['milo/runtime', `imageTag=${revision}`],
    ]
  )
  // An empty tag list is no published image, and a repository Foundation does not name stops the release.
  assert.deepEqual(
    await unpublishedImages({
      find: async () => ({ imageDetails: [] }),
      foundation,
      region: 'ap-northeast-1',
      revision,
      images: ['worker'],
    }),
    ['worker']
  )
  await assert.rejects(
    unpublishedImages({ find, foundation: {}, region: 'ap-northeast-1', revision, images: ['worker'] }),
    /names no worker repository/
  )
})

test('a release keeps the zips already stored under its commit and builds only the others', async () => {
  const { unpublishedZips } = await import('./deploy/packages.mjs')
  const zips = ['api', 'deploy-steps']
  const missing = async (answers) => {
    const asked = []
    const find = async (...parts) => {
      const key = parts[parts.indexOf('--key') + 1]
      asked.push(key)
      return answers[key] ?? null
    }
    const left = await unpublishedZips({ find, bucket: 'builds', region, revision, zips })
    assert.deepEqual(
      asked,
      zips.map((zip) => `lambda/${zip}/${revision}.zip`)
    )
    return left
  }
  const stored = { ChecksumSHA256: `${'Q'.repeat(42)}w=` }
  const [api, steps] = zips.map((zip) => `lambda/${zip}/${revision}.zip`)
  assert.deepEqual(await missing({}), zips)
  // A rollback deploys an earlier commit again, whose zip a build with a later C compiler need not equal.
  assert.deepEqual(await missing({ [api]: stored }), ['deploy-steps'])
  assert.deepEqual(await missing({ [api]: stored, [steps]: stored }), [])
  // One without its SHA-256 cannot be pinned, so the builder is asked for it and says so.
  assert.deepEqual(await missing({ [api]: stored, [steps]: {} }), ['deploy-steps'])
  const denied = async () => {
    throw new Error('AccessDenied')
  }
  await assert.rejects(
    unpublishedZips({ find: denied, bucket: 'builds', region, revision, zips }),
    /AccessDenied/
  )
})

test('the CDK environment is created only when CloudFormation answers that there is none', async () => {
  const run = async (find) => {
    const cdkCalls = []
    const result = await ensureCdkEnvironment({
      find,
      cdk: async (...parts) => cdkCalls.push(parts),
      account,
      region,
    }).catch((error) => error)
    return { result, cdkCalls }
  }
  const stack = (StackStatus) => async () => ({ Stacks: [{ StackStatus }] })
  for (const existing of ['CREATE_COMPLETE', 'UPDATE_ROLLBACK_COMPLETE', 'CREATE_IN_PROGRESS'])
    assert.deepEqual((await run(stack(existing))).cdkCalls, [], existing)
  // A stack an earlier bootstrap failed to create is no environment; the CDK CLI replaces it.
  for (const missing of [async () => null, stack('ROLLBACK_COMPLETE')])
    assert.deepEqual((await run(missing)).cdkCalls, [
      ['bootstrap', `aws://${account}/${region}`, '--app', 'cdk.out'],
    ])
  // A denied or throttled read says nothing about the environment, so an existing one is never bootstrapped over.
  const denied = await run(async () => {
    throw new Error('AccessDenied')
  })
  assert.match(denied.result.message, /AccessDenied/)
  assert.deepEqual(denied.cdkCalls, [])
})

test('the CI deployment creates a missing CDK environment from the CI assembly', async () => {
  const { result, calls } = await ciDeployment({
    argv: ['--repository', 'milo'],
    repositoryExists: true,
    environment: async () => null,
  })
  assert.ok(!(result instanceof Error), result?.stack)
  const at = (word) => calls.findIndex((call) => call.includes(word))
  assert.ok(at('synth:ci') >= 0 && at('synth:ci') < at('bootstrap') && at('bootstrap') < at('deploy'))
  assert.deepEqual(calls[at('bootstrap')].slice(-3), [`aws://${account}/${region}`, '--app', 'cdk.out.ci'])
})

test('the CI deployment stops when it cannot read the CDK environment', async () => {
  const { result, calls } = await ciDeployment({
    argv: ['--repository', 'milo'],
    repositoryExists: true,
    environment: async () => {
      throw new Error('AccessDenied')
    },
  })
  assert.match(result.message, /AccessDenied/)
  assert.ok(!calls.some((call) => call.includes('bootstrap') || call.includes('execute-change-set')))
})

test('the Code Runtime check passes only a ready answer at the expected revision', async () => {
  const probe = async (answer) => {
    let sent
    const result = await probeRuntime({
      env: {},
      platform: { CodeRuntimeArn: 'runtime-arn' },
      region,
      revision,
      expectedRevision: configurationRevision,
      run: async (program, args) => {
        sent = JSON.parse(args[args.indexOf('--payload') + 1])
        writeFileSync(args.at(-1), JSON.stringify(answer))
        return ''
      },
    }).catch((error) => error)
    return { result, sent }
  }
  const ready = await probe({ error: null, readiness: { runtime: true } })
  assert.equal(ready.result, undefined)
  assert.equal(ready.sent.operation, 'probe')
  assert.equal(ready.sent.expectedRevision, configurationRevision)
  for (const answer of [
    { error: null, readiness: { runtime: false } },
    { error: null },
    { error: 'revision_mismatch', readiness: { runtime: true } },
    {},
  ])
    assert.match((await probe(answer)).result.message, /Code Runtime is not ready/, JSON.stringify(answer))
})

/** The Lambda zips a release deploys. */
const ZIP_NAMES = Object.keys(LAMBDA_PACKAGES)

/**
 * An update of an installation against recorded AWS, CDK and local calls. Every component already runs `from`: by
 * default the commit itself, so nothing is built; otherwise the builder is asked for what is not in `published`, the
 * images and zips an earlier run left under the commit. `dirty` is what git reports as changed, `alarms` the
 * described rollback alarms, `table` the DynamoDB table to adopt, `ready` whether the Code Runtime answers ready.
 * `unexecuted` is a stack an earlier run stopped before, whose first change set never ran.
 */
async function installationUpdate({
  argv = [],
  from = revision,
  published = [],
  dirty = '',
  alarms = [],
  table = null,
  ready = true,
  changes = {},
  bootstrapped = true,
  unexecuted = null,
} = {}) {
  const { deploy } = await import('./deploy.mjs')
  const { COMMIT_PARAMETERS } = await import('./deploy/rules.mjs')
  const calls = []
  const output = []
  const deployed = {
    MiloFoundation: {
      Outputs: {
        BuildSourceBucket: 'sources',
        CanonicalTableName: 'canonical',
        ImageBuilderProject: 'builder',
        ...Object.fromEntries(IMAGES.map((image) => [`${image}RepositoryUri`, `registry/milo/${image}`])),
      },
    },
    MiloEdge: { Outputs: { WebAclArn: 'web-acl-arn' } },
    MiloPlatform: {
      Parameters: Object.fromEntries(Object.values(COMMIT_PARAMETERS).map((key) => [key, from])),
      Outputs: { PublicUrl: 'https://milo.example', CodeRuntimeArn: 'runtime-arn' },
    },
  }
  // What the registry and the bucket hold; the builder adds the rest.
  let stored = from === revision ? [...IMAGES, ...ZIP_NAMES] : published
  const answer = async (...parts) => {
    calls.push(parts)
    const action = parts.slice(0, 2).join(' ')
    const option = (name) => parts[parts.indexOf(name) + 1]
    const name = option('--stack-name')
    const reviewed =
      name === unexecuted && !calls.some((call) => call[1] === 'execute-change-set' && call.includes(name))
    if (action === 'sts get-caller-identity') return { Account: account }
    if (action === 'lambda get-account-settings')
      return { AccountLimit: { ConcurrentExecutions: 1000, UnreservedConcurrentExecutions: 1000 } }
    if (action === 'cloudformation describe-stacks') {
      if (name === 'CDKToolkit') return bootstrapped ? { Stacks: [{}] } : null
      if (reviewed) return { Stacks: [{ StackName: name, StackStatus: 'REVIEW_IN_PROGRESS' }] }
      const { Parameters = {}, Outputs = {} } = deployed[name]
      return {
        Stacks: [
          {
            StackName: name,
            StackStatus: 'UPDATE_COMPLETE',
            Parameters: Object.entries(Parameters).map(([ParameterKey, ParameterValue]) => ({
              ParameterKey,
              ParameterValue,
            })),
            Outputs: Object.entries(Outputs).map(([OutputKey, OutputValue]) => ({ OutputKey, OutputValue })),
          },
        ],
      }
    }
    if (action === 'cloudformation get-template')
      return {
        TemplateBody: reviewed
          ? ''
          : {
              Resources: {
                CodeRuntime: {
                  Type: 'AWS::BedrockAgentCore::Runtime',
                  Properties: { EnvironmentVariables: { MILO_MODEL: 'deployed-model' } },
                },
              },
            },
      }
    if (action === 'cloudformation describe-change-set')
      return { Status: 'CREATE_COMPLETE', Changes: changes[name] ?? [] }
    if (action === 'cloudformation execute-change-set') return null
    if (action === 'dynamodb list-tables' || action === 'bedrock-agentcore-control list-agent-runtimes')
      return {}
    if (action === 'bedrock get-inference-profile') return { status: 'ACTIVE' }
    if (action === 'dynamodb describe-table') return table && { Table: table }
    if (action === 'dynamodb describe-continuous-backups') return {}
    if (action === 'cloudwatch describe-alarms') return { MetricAlarms: alarms }
    if (action === 's3api head-object')
      return stored.includes(option('--key').split('/')[1]) ? { ChecksumSHA256: `${'A'.repeat(43)}=` } : null
    if (action === 'ecr describe-images')
      return stored.includes(option('--repository-name').split('/')[1]) ? { imageDetails: [{}] } : null
    if (action === 's3 sync') return null
    if (action === 'codebuild start-build') {
      stored = [...IMAGES, ...ZIP_NAMES]
      return { build: { id: 'build-1' } }
    }
    if (action === 'codebuild batch-get-builds')
      return { builds: [{ currentPhase: 'COMPLETED', buildStatus: 'SUCCEEDED' }] }
    throw new Error(`unexpected aws ${parts.join(' ')}`)
  }
  const run = async (program, args) => {
    calls.push([program, ...args])
    if (program === 'git') return args[0] === 'status' ? dirty : revision + '\n'
    if (program === 'aws')
      writeFileSync(args.at(-1), JSON.stringify({ error: null, readiness: { runtime: ready } }))
    return ''
  }
  const result = await deploy(argv, {
    makeClients: () => ({
      env: {},
      aws: answer,
      probe: answer,
      find: answer,
      cdk: async (...parts) => calls.push(['cdk', ...parts]),
    }),
    run,
    prepare: async () => {},
    read: () => alarmTemplate(),
    wait: async () => {},
    write: (text) => output.push(text),
  }).catch((error) => error)
  const executed = calls
    .filter((parts) => parts[1] === 'execute-change-set')
    .map((parts) => parts[parts.indexOf('--stack-name') + 1])
  return { result, calls, executed, output: output.join('') }
}
const at = (calls, match) => calls.findIndex((parts) => match(parts.join(' ')))

test('the installation command continues a first installation that stopped before Platform was made', async () => {
  const { result, executed, output } = await installationUpdate({ unexecuted: 'MiloPlatform' })
  assert.ok(!(result instanceof Error), result?.stack)
  assert.equal(executed.at(-1), 'MiloPlatform')
  // Nothing is deployed whose model it could keep.
  assert.match(output, /work model: \S+, the default/)
})

test('an installation update deploys Foundation and Edge before Platform and checks the Code Runtime last', async () => {
  const { result, calls, executed } = await installationUpdate({
    alarms: [described('milo-api-errors')],
  })
  assert.ok(!(result instanceof Error), result?.stack)
  assert.deepEqual(executed.slice(0, 2).toSorted(), ['MiloEdge', 'MiloFoundation'])
  assert.deepEqual(executed.slice(2), ['MiloPlatform'])
  const platform = at(calls, (call) => call.startsWith('cdk deploy MiloPlatform'))
  // The app is synthesized before any stack changes; the readiness check follows Platform.
  assert.ok(
    at(calls, (call) => call.startsWith('cdk synth')) < at(calls, (call) => call.startsWith('cdk deploy'))
  )
  assert.ok(platform < at(calls, (call) => call.includes('invoke-agent-runtime')))
  assert.ok(calls[platform].includes(described('milo-api-errors').AlarmArn))
  assert.ok(!calls.some((parts) => parts.includes('bootstrap')))
})

test('an account without CDK environments gets each once, from the one synthesized assembly', async () => {
  for (const [operating, environments] of [
    ['ap-northeast-1', ['ap-northeast-1', 'us-east-1']],
    // Edge's Region: the two stacks share the environment.
    ['us-east-1', ['us-east-1']],
  ]) {
    vi.stubEnv('MILO_REGION', operating)
    const { result, calls } = await installationUpdate({ bootstrapped: false })
    assert.ok(!(result instanceof Error), result?.stack)
    // A CLI given the app instead of its assembly synthesizes it, and two at once refuse each other.
    const cdk = calls.filter(([program]) => program === 'cdk').map(([, ...parts]) => parts)
    const actions = cdk.map(([action]) => action)
    assert.equal(actions.filter((action) => action === 'synth').length, 1)
    assert.ok(actions.indexOf('synth') < actions.indexOf('bootstrap'))
    assert.ok(actions.lastIndexOf('bootstrap') < actions.indexOf('deploy'))
    assert.deepEqual(
      cdk.filter(([action]) => action === 'bootstrap').toSorted((a, b) => a[1].localeCompare(b[1])),
      environments.map((target) => ['bootstrap', `aws://${account}/${target}`, '--app', 'cdk.out'])
    )
  }
})

test('a release asks the builder only for the images and zips not yet stored under its commit', async () => {
  // A commit this clone does not know, so every component counts as changed.
  const from = 'd'.repeat(40)
  const requested = ({ calls }) =>
    calls
      .filter((parts) => parts[1] === 'start-build')
      .map((parts) => {
        const asked = (name) =>
          parts.find((part) => part.startsWith(`name=${name},`))?.match(/value=([^,]*)/)[1] ?? ''
        return [...asked('MILO_COMPONENTS').split(' '), ...asked('MILO_ZIPS').split(' ')].filter(Boolean)
      })
  const every = [...IMAGES, ...ZIP_NAMES]
  const some = [IMAGES[0], ZIP_NAMES[0]]
  for (const [published, expected] of [
    [[], [every]],
    [some, [every.filter((component) => !some.includes(component))]],
    [every, []],
  ]) {
    const update = await installationUpdate({ from, published })
    assert.ok(!(update.result instanceof Error), update.result?.stack)
    assert.deepEqual(requested(update), expected)
    for (const component of published) assert.match(update.output, new RegExp(`${component} .*; kept`))
    assert.ok(update.executed.includes('MiloPlatform'))
  }
})

test('an installation with a first operator reports where the temporary password is', async () => {
  const { result, output } = await installationUpdate({ argv: ['--operator', 'operator@example.com'] })
  assert.ok(!(result instanceof Error), result?.stack)
  const told = output.split('\n').find((line) => line.includes('SecureString'))
  for (const part of ['operator@example.com', '/milo/operator/initial-password'])
    assert.ok(told?.includes(part), part)
})

test('an installation update stops before it changes any stack when a precondition fails', async () => {
  for (const [name, options, message] of [
    ['uncommitted changes', { dirty: ' M server/Cargo.toml\n' }, /Commit or stash/],
    [
      'a rollback alarm in ALARM',
      { alarms: [described('milo-dispatcher-errors', 'ALARM')] },
      /milo-dispatcher-errors is already in ALARM/,
    ],
    [
      'a table to adopt that does not exist',
      { argv: ['--canonical-table', 'restored'] },
      /no DynamoDB table of that name/,
    ],
    [
      'a table to adopt that is not canonical',
      {
        argv: ['--canonical-table', 'restored'],
        table: {
          TableName: 'restored',
          TableArn: `arn:aws:dynamodb:ap-northeast-1:${account}:table/restored`,
          TableStatus: 'ACTIVE',
          KeySchema: [{ AttributeName: 'id', KeyType: 'HASH' }],
          AttributeDefinitions: [{ AttributeName: 'id', AttributeType: 'S' }],
        },
      },
      /restored/,
    ],
  ]) {
    const { result, calls, executed } = await installationUpdate(options)
    assert.ok(result instanceof Error, name)
    assert.match(result.message, message, name)
    assert.deepEqual(executed, [], name)
    assert.ok(!calls.some((parts) => parts[0] === 'cdk' && parts[1] === 'deploy'), name)
  }
})

test('an update that would lose Foundation data leaves Platform unchanged', async () => {
  const { result, executed } = await installationUpdate({
    changes: {
      MiloFoundation: [
        {
          ResourceChange: {
            Action: 'Modify',
            LogicalResourceId: 'Canonical',
            ResourceType: 'AWS::DynamoDB::Table',
            Replacement: 'True',
          },
        },
      ],
    },
  })
  assert.match(result.message, /MiloFoundation would lose retained data/)
  assert.ok(!executed.includes('MiloFoundation') && !executed.includes('MiloPlatform'))
})

test('--no-rollback-triggers deploys Platform while an alarm fires and names it', async () => {
  const { result, calls, executed, output } = await installationUpdate({
    argv: ['--no-rollback-triggers'],
    alarms: [described('milo-dispatcher-errors', 'ALARM')],
  })
  assert.ok(!(result instanceof Error), result?.stack)
  assert.ok(executed.includes('MiloPlatform'))
  const platform = calls.find((parts) => parts.slice(0, 3).join(' ') === 'cdk deploy MiloPlatform')
  assert.ok(!platform.some((part) => String(part).startsWith('arn:aws:cloudwatch')))
  assert.match(output, /in ALARM before it: milo-dispatcher-errors/)
})

test('an update whose Code Runtime does not answer ready is reported as failed', async () => {
  const { result, output } = await installationUpdate({ ready: false })
  assert.match(result.message, /Code Runtime is not ready/)
  assert.ok(!output.includes('address: '))
})
