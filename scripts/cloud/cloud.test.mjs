import { afterAll as after, test } from 'vitest'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { chmodSync, mkdirSync, mkdtempSync, writeFileSync, readFileSync, existsSync, rmSync } from 'node:fs'
import { join, dirname, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { ROOT, hash, json } from './common.mjs'
import { GO_VERSION } from './build-go.mjs'
import { buildInput, prepareContext, verifyContext } from './context.mjs'
import { validateImage, buildArguments } from './build-image.mjs'
import { prepareTools, verifyTools } from './tools-context.mjs'
import { assemblyManifest } from './synth-manifest.mjs'
import { operatorCommands, verifyRelease } from './verify-release.mjs'
import { ensureCdkEnvironment, platformCreated, preflightRegion, probeRuntime } from './deploy/checks.mjs'

const local = fileURLToPath(new URL('./.local/', import.meta.url))
mkdirSync(local, { recursive: true })
const root = mkdtempSync(join(local, 'cloud-test-'))
after(() => rmSync(root, { recursive: true, force: true }))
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
    'server/go.mod',
    'server/cmd/api/main.go',
    'server/cmd/api/user.env',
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
    ['server/cmd/api/main.go', 'server/go.mod']
  )
  assert.equal(verifyContext(out).sourceCommit, revision)
  assert.equal(existsSync(join(out, '.env')), false)
  put(join(out, 'user.env'), 'not a real credential')
  assert.throws(() => verifyContext(out), /Unexpected context input/)
  for (const file of [
    'server/cmd/api/.env.production',
    'server/internal/api/key.pem',
    'packages/runner/node_modules/index.js',
    'scripts/cloud/.local/proof.json',
  ])
    assert.equal(buildInput(file), false)
  // Every image and zip is built from the Go module and the Code Runtime's own files: no Node.js workspace,
  // or package source enters the context.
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
  // The Go server builds from its module, sources and embedded contract documents; its tests and fixtures stay out.
  for (const file of [
    'server/go.mod',
    'server/go.sum',
    'server/cmd/runtime/main.go',
    'server/internal/runtime/app/runtime.go',
    'server/internal/contract/runtime/schema/runtimeInput.json',
    'server/internal/contract/runtime/answers/planOutput.json',
  ])
    assert.equal(buildInput(file), true, file)
  for (const file of [
    'server/internal/runtime/app/runtime_test.go',
    'server/internal/runtime/prompts/testdata/typescript-prompts.json',
    'server/internal/runtime/prompts/testdata/generate.mjs',
    'server/internal/contract/runtime/schema/../../../../.env',
  ])
    assert.equal(buildInput(file), false, file)
  put(join(out, 'server/cmd/api/main.go'), 'changed')
  assert.throws(() => verifyContext(out), /Changed context input/)
})

test('every file a non-test Go package builds from or embeds is a build input', () => {
  // Go names exactly what a build reads, so no embedded document can be left out of the release context.
  // The module's listing is larger than the default 1 MiB buffer.
  const listed = execFileSync('go', ['list', '-json', './...'], {
    cwd: join(ROOT, 'server'),
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  })
  const packages = JSON.parse(`[${listed.replace(/\}\n\{/g, '},{')}]`)
  const files = packages.flatMap((item) =>
    [...(item.GoFiles ?? []), ...(item.EmbedFiles ?? [])].map((file) => relative(ROOT, join(item.Dir, file)))
  )
  assert.ok(
    files.some((file) => file.endsWith('.json')),
    'some package embeds documents'
  )
  assert.deepEqual(
    files.filter((file) => !buildInput(file)),
    []
  )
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
  put(join(milo, 'server/go.mod'), 'module example.test/milo\n')
  put(join(milo, 'server/cmd/api/main.go'), 'package main\n')
  put(join(top, 'other/server/go.mod'), 'module example.test/other\n')
  at('init', '--quiet', '--initial-branch=main')
  at('add', '-A')
  at('commit', '--quiet', '-m', 'projects')
  const head = at('rev-parse', 'HEAD')
  put(join(top, 'other/notes.md'), 'work in progress\n')
  const manifest = prepareContext(milo, join(root, 'monorepo-context'), head)
  assert.deepEqual(
    manifest.files.map((file) => file.path),
    ['server/cmd/api/main.go', 'server/go.mod']
  )
  put(join(milo, 'server/cmd/api/extra.go'), 'package main\n')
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
    goApi: {
      aliasArn: `${lambdaArn('milo-go-api')}:live`,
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
    goApiUrl: {
      FunctionUrl: `https://abcdefghijklmnopqrstuvwxyz012345.lambda-url.${region}.on.aws/`,
      FunctionArn: expected.goApi.aliasArn,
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
    goApiLambdaPolicy: {
      Policy: {
        Statement: [
          ['lambda:InvokeFunctionUrl', { StringEquals: { 'lambda:FunctionUrlAuthType': 'AWS_IAM' } }],
          ['lambda:InvokeFunction', { Bool: { 'lambda:InvokedViaFunctionUrl': 'true' } }],
        ].map(([Action, condition]) => ({
          Effect: 'Allow',
          Principal: { Service: 'cloudfront.amazonaws.com' },
          Action,
          Resource: expected.goApi.aliasArn,
          Condition: {
            ArnLike: { 'AWS:SourceArn': `arn:aws:cloudfront::${account}:distribution/E1TESTDISTRIBUTION` },
            ...condition,
          },
        })),
      },
    },
    goApiAlias: { AliasArn: expected.goApi.aliasArn, FunctionVersion: '5' },
    goApiFunction: {
      Configuration: {
        Version: '5',
        State: 'Active',
        LastUpdateStatus: 'Successful',
        PackageType: 'Zip',
        Runtime: 'provided.al2023',
        Architectures: ['arm64'],
        CodeSha256: expected.goApi.codeSha256,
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
    // Each control step runs its own Go command of the control image, with nothing in front of it.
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
      value.goApiAlias.FunctionVersion = '$LATEST'
    },
    (value) => {
      value.goApiUrl.AuthType = 'NONE'
    },
    (value) => {
      value.goApiUrl.InvokeMode = 'BUFFERED'
    },
    (value) => {
      // A URL of the function's other versions, not of the live alias.
      value.goApiUrl.FunctionArn = value.goApiUrl.FunctionArn.replace(/:live$/, '')
    },
    (value) => {
      value.goApiLambdaPolicy.Policy.Statement.pop()
    },
    (value) => {
      value.goApiLambdaPolicy.Policy.Statement[0].Resource = '*'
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
    // The Go API's live version must hold exactly the zip its commit built, as an arm64 zip on the OS-only runtime.
    (value) => {
      value.goApiFunction.Configuration.CodeSha256 = `${'Y'.repeat(42)}w=`
    },
    (value) => {
      value.goApiFunction.Configuration.PackageType = 'Image'
    },
    (value) => {
      value.goApiFunction.Configuration.Runtime = 'nodejs26.x'
    },
    (value) => {
      value.goApiFunction.Configuration.Architectures = ['x86_64']
    },
    (value) => {
      value.goApiAlias.FunctionVersion = '4'
    },
    (value) => {
      value.goApiFunction.Configuration.Environment.Variables.MILO_REVISION = configurationRevision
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
      value.goApiLambdaPolicy.Policy.Statement[0].Condition.ArnLike['AWS:SourceArn'] = '*'
    },
    (value) => {
      value.goApiLambdaPolicy.Policy.Statement[1].Principal = { Service: 'apigateway.amazonaws.com' }
    },
    (value) => {
      delete value.goApiLambdaPolicy.Policy.Statement[1].Condition.Bool
    },
    (value) => {
      value.goApiLambdaPolicy.Policy.Statement.push({ ...value.goApiLambdaPolicy.Policy.Statement[0] })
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
  // A release whose Go API zip is not pinned is not accepted, nor one without the control image.
  const { goApi: _goApi, ...unpinned } = expected
  assert.throws(() => verifyRelease(unpinned, evidence), /Go API zip evidence missing/)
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
        target(value).Arn = expected.goApi.aliasArn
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
  // The Go API's alias, the version it names, that alias's invocation policy and its Function URL.
  assert.deepEqual(
    commands.filter((command) => command.file.startsWith('goApi')).map((command) => command.argv.slice(3, 9)),
    [
      [
        'lambda',
        'get-alias',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-go-api`,
        '--name',
        'live',
      ],
      [
        'lambda',
        'get-function',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-go-api`,
        '--qualifier',
        '5',
      ],
      [
        'lambda',
        'get-policy',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-go-api`,
        '--qualifier',
        'live',
      ],
      [
        'lambda',
        'get-function-url-config',
        '--function-name',
        `arn:aws:lambda:${region}:${account}:function:milo-go-api`,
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
    ingress(operatorCommands(expected, { distribution: evidence.distribution, goApiUrl: evidence.goApiUrl })),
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
  const deployed = { worker: 'a'.repeat(40), 'go-api': 'a'.repeat(40) }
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
      'go-api': 'a'.repeat(40),
      'deploy-steps': 'a'.repeat(40),
      configuration: 'c'.repeat(40),
    }
  const zips = ['go-api', 'deploy-steps']
  const zipCommits = ['GoApiSourceCommit', 'DeployStepsSourceCommit']
  const plan = (paths) => releasePlan({ revision, deployed, changed: () => paths })
  // A change of the documents alone updates no image, no zip and no stack parameter.
  assert.deepEqual(plan(['SPEC.md']), {
    revision,
    images: [],
    zips: [],
    parameters: {
      WorkerSourceCommit: deployed.worker,
      RuntimeSourceCommit: deployed.runtime,
      GoApiSourceCommit: deployed['go-api'],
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
  // A Go server change rebuilds the control image, the Code Runtime and every Go zip, and moves their commits.
  for (const path of [
    'server/internal/runtime/runner/runner.go',
    'server/internal/control/pass.go',
    'server/cmd/dispatcher/main.go',
    'server/cmd/conductor-step/main.go',
    'server/go.sum',
    'server/internal/contract/store/schema/definitions/Analysis.json',
    'server/internal/store/table/table.go',
  ]) {
    const server = plan([path])
    assert.deepEqual([path, server.images, server.zips], [path, ['worker', 'runtime'], zips])
    assert.equal(server.parameters.RuntimeSourceCommit, revision)
    assert.equal(server.parameters.WorkerSourceCommit, revision)
    for (const name of zipCommits) assert.equal(server.parameters[name], revision, name)
    assert.equal(server.stack, true)
  }
  // The zips and the images hold the module's sources only: a Go test or fixture leaves them alone.
  for (const path of [
    'server/internal/store/store_test.go',
    'server/internal/store/testdata/codec.json',
    'server/cmd/runtime-verify/main_test.go',
  ]) {
    assert.deepEqual(plan([path]).zips, [], path)
    assert.deepEqual(plan([path]).images, [], path)
  }
  // The one Go build every zip and image takes its executables from rebuilds them all.
  assert.deepEqual(
    [plan(['scripts/cloud/build-go.mjs']).images, plan(['scripts/cloud/build-go.mjs']).zips],
    [['worker', 'runtime'], zips]
  )
  // The control image's Dockerfile rebuilds the control image alone.
  assert.deepEqual(
    [plan(['server/Control.Dockerfile']).images, plan(['server/Control.Dockerfile']).zips],
    [['worker'], []]
  )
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
  const { 'go-api': _never, ...before } = deployed
  const first = releasePlan({ revision, deployed: before, changed: () => ['SPEC.md'] })
  assert.deepEqual(
    [first.images, first.zips, first.parameters.GoApiSourceCommit, first.parameters.WorkerSourceCommit],
    [[], ['go-api'], revision, deployed.worker]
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

test('the control image holds the release executables of the Go control steps and compiles nothing, with no Node.js', async () => {
  const { COMMANDS } = await import('./build-go.mjs')
  const { CONTROL_COMMANDS } = await import('./build-image.mjs')
  const { CONTROL_COMMANDS: functions } = await import('../../packages/infra/src/lambda-packages.ts')
  assert.doesNotMatch(
    readFileSync(join(ROOT, 'server/Control.Dockerfile'), 'utf8'),
    /go build|golang|\bnode\b|npm|\bbun\b/
  )
  // The executables of the release's one Go build; each function's command is one of them.
  assert.deepEqual(Object.keys(CONTROL_COMMANDS), COMMANDS.worker)
  assert.deepEqual(functions, {
    dispatcher: CONTROL_COMMANDS.dispatcher,
    conductorStep: CONTROL_COMMANDS['conductor-step'],
  })
})

test('the Code Runtime release image compiles nothing and holds no development executable', () => {
  const file = readFileSync(join(ROOT, 'packages/runner/AgentCore.Dockerfile'), 'utf8')
  assert.doesNotMatch(file, /go build|golang/)
  assert.doesNotMatch(
    file.slice(0, file.indexOf('FROM runtime AS development')),
    /runtime-development|runtime-verify|fixtureserver/
  )
})

test('the control image probe accepts its revision, git and every Go command failing closed, and nothing less', async () => {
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
      change('Modify', 'GoApiVersion', 'AWS::Lambda::Version', 'True'),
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
    GoApiErrorsAlarm: {
      Type: 'AWS::CloudWatch::Alarm',
      Properties: { AlarmName: `${namespace}-go-api-errors` },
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
    'team-a-go-api-errors',
    'team-a-dispatcher-errors',
    'team-a-conductor-step-errors',
    'team-a-conductor-executions-failed',
  ])
  // A template that no longer declares an alarm leaves it out: CloudFormation fails on a trigger that is gone.
  const fewer = alarmTemplate()
  delete fewer.Resources.ConductorStepErrorsAlarm
  fewer.Resources.DispatcherErrorsAlarm.Condition = 'Something'
  assert.deepEqual(rollbackAlarmNames(fewer), ['milo-go-api-errors', 'milo-conductor-executions-failed'])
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
    described('team-a-go-api-errors'),
    described('team-a-dispatcher-errors', 'INSUFFICIENT_DATA'),
    described('team-a-conductor-step-errors'),
    // Another alarm CloudWatch answered with is not a trigger.
    described('other-go-api-errors', 'ALARM'),
  ])
  assert.deepEqual(
    triggers.map((trigger) => trigger.name),
    ['team-a-go-api-errors', 'team-a-dispatcher-errors', 'team-a-conductor-step-errors']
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
      described('team-a-go-api-errors', 'ALARM'),
      described('team-a-dispatcher-errors'),
      described('other-conductor-step-errors', 'ALARM'),
    ]),
    [
      'rollback triggers: none (--no-rollback-triggers); this Platform deployment does not roll back on an alarm',
      'rollback alarms in ALARM before it: team-a-go-api-errors',
    ]
  )
  assert.equal(noRollbackReport(names, [])[1], 'rollback alarms in ALARM before it: none')

  // An alarm already alarming would roll the update back at once: the release stops and names it.
  assert.throws(
    () =>
      rollbackTriggers(names, [
        described('team-a-go-api-errors'),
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
function deployment({ statuses, alarms = [], stack = 'MiloPlatform', changes = [], template = '{}' }) {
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
  const triggers = [described('milo-go-api-errors'), described('milo-dispatcher-errors')].map((alarm) => ({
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
    alarms: [described('milo-go-api-errors'), described('milo-dispatcher-errors', 'ALARM')],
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
        triggers: [described('milo-go-api-errors'), described('milo-dispatcher-errors')].map((alarm) => ({
          name: alarm.AlarmName,
          arn: alarm.AlarmArn,
        })),
      }
    ),
    (error) =>
      error.message.includes('MiloPlatform was rolled back to its previous deployment') &&
      error.message.includes('Rollback trigger in ALARM: milo-dispatcher-errors.') &&
      !error.message.includes('milo-go-api-errors') &&
      error.message.includes('Rollback triggered by alarm milo-dispatcher-errors')
  )
  // The waiter read the stack until the rollback had finished, and never reported a deployment.
  assert.equal(fake.calls.filter((parts) => parts[1] === 'describe-stacks').length, 4)
  assert.ok(!fake.written.join('').includes('deployed'))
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
    'go-api': 'a'.repeat(40),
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
  assert.equal(platformCreated(null), false)
  for (const status of ['REVIEW_IN_PROGRESS', 'CREATE_FAILED', 'ROLLBACK_COMPLETE', 'ROLLBACK_FAILED'])
    assert.equal(platformCreated({ StackStatus: status }), false, status)
  for (const status of [
    'CREATE_COMPLETE',
    'UPDATE_COMPLETE',
    'UPDATE_ROLLBACK_COMPLETE',
    'UPDATE_IN_PROGRESS',
  ])
    assert.equal(platformCreated({ StackStatus: status }), true, status)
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
 * exist. Deleting an Edge stack fails `edgeFailures` times.
 */
async function removalAccount(
  namespaces,
  { region = 'ap-northeast-1', edgeFailures = 0, bucketVersions = 2 } = {}
) {
  const { NOT_FOUND } = await import('./deploy/shell.mjs')
  const { stackNames } = await import('../../packages/infra/src/config.ts')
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
  add('CDKToolkit', region, { StagingBucket: item('AWS::S3::Bucket', 'cdk-staging', 'Retain') })
  for (const namespace of namespaces) {
    const names = stackNames(namespace)
    const lambda = (at, name) => `arn:aws:lambda:${at}:${account}:function:${name}`
    add(names.platform, region, {
      GoApiFunction: item('AWS::Lambda::Function', `${namespace}-go-api`, undefined, {
        FunctionName: `${namespace}-go-api`,
      }),
      UserPool6BA7E5F2: item('AWS::Cognito::UserPool', `${region}_${namespace}`, 'Retain'),
      CodeRuntime: item('AWS::BedrockAgentCore::Runtime', `${namespace}_code-abc`, 'RetainExceptOnCreate'),
      GoApiLogs3D05D88B: item(
        'AWS::Logs::LogGroup',
        `/aws/lambda/${namespace}-go-api`,
        'RetainExceptOnCreate'
      ),
      GoApiVersion: item('AWS::Lambda::Version', `${lambda(region, `${namespace}-go-api`)}:3`, 'Retain'),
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
        const resources = Object.entries(stackOf(value('--stack-name')).resources).map(([id, resource]) => [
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
    ['team-a-go-api']
  )
  const listed = world.output.filter((line) => line.startsWith('  ')).join('\n')
  for (const name of [
    'team-a-table',
    'team-a-artifacts',
    'team-a-web',
    'team-a/worker',
    'team-a/data-encryption',
    '/aws/lambda/team-a-go-api',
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

/**
 * A source context of `revision` holding a Go module whose `cmd/api` is `main`, like a commit's.
 */
function goContext(name, main) {
  const workspace = join(root, `${name}-workspace`)
  const files = {
    'server/go.mod': 'module example.com/stub\n\ngo 1.27\n',
    'server/cmd/api/main.go': main,
    // The images' commands, each a program of its own.
    ...Object.fromEntries(
      ['dispatcher', 'conductor-step', 'runtime', 'runtime-worker'].map((name) => [
        `server/cmd/${name}/main.go`,
        `package main\n\nimport "fmt"\n\nfunc main() { fmt.Println(${JSON.stringify(name)}) }\n`,
      ])
    ),
  }
  for (const [file, content] of Object.entries(files)) put(join(workspace, file), content)
  const git = (args) =>
    args[0] === 'rev-parse' ? revision : args[0] === 'status' ? '' : Object.keys(files).join('\0') + '\0'
  const context = join(root, `${name}-context`)
  prepareContext(workspace, context, revision, git)
  return context
}

const STUB_API = `package main

import (
	"flag"
	"fmt"
	"net/http"
)

func main() {
	listen := flag.String("listen", "", "local HTTP address")
	flag.Parse()
	if *listen == "" {
		return
	}
	http.ListenAndServe(*listen, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Set-Cookie", "milo_session=go; Path=/")
		fmt.Fprintf(w, "go %s %s", r.Method, r.URL.RequestURI())
	}))
}
`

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

test('a release builds its Go executables once, and two builds of one commit are the same bytes whatever else they build', async () => {
  const { buildExecutables, verifyExecutables } = await import('./build-go.mjs')
  // Two contexts of the same commit in different directories, the second built with an empty build cache, as
  // on a fresh builder host, and the first with every component, the second with a zip alone.
  const cached = process.env.GOCACHE
  const builds = [
    ['go-a', ['go-api', 'worker', 'runtime']],
    ['go-b', ['go-api']],
  ].map(([name, components], index) => {
    const context = goContext(name, STUB_API)
    const out = join(root, `${name}-executables`)
    if (index) process.env.GOCACHE = mkdtempSync(join(root, 'go-cache-'))
    try {
      const manifest = buildExecutables({ context, revision, components, out })
      return { context, out, manifest }
    } finally {
      if (cached === undefined) delete process.env.GOCACHE
      else process.env.GOCACHE = cached
    }
  })
  const [all, one] = builds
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
    [all.manifest.go, all.manifest.platform, all.manifest.sourceCommit],
    [GO_VERSION, 'linux/arm64', revision]
  )
  for (const file of all.manifest.files) {
    const bytes = readFileSync(join(all.out, file.path))
    assert.equal(hash(bytes), file.sha256)
    // An AArch64 ELF executable, whatever this machine is.
    assert.equal(bytes.subarray(1, 4).toString(), 'ELF')
    assert.equal(bytes.readUInt16LE(18), 183)
  }
  // A zip or an image takes executables only of its own context, unchanged, with every command it needs.
  const source = verifyContext(all.context)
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
  // A changed context, another revision, an existing output, another toolchain or an unknown component builds
  // nothing.
  const fake = join(root, 'fake-go')
  put(fake, '#!/bin/sh\necho go1.26.0\n')
  chmodSync(fake, 0o755)
  const refused = (settings) =>
    buildExecutables({
      context: all.context,
      revision,
      components: ['go-api'],
      out: join(root, 'refused'),
      ...settings,
    })
  assert.throws(() => refused({ go: fake }), /built with go1\.27\.5, not go1\.26\.0/)
  assert.throws(() => refused({ revision: 'c'.repeat(40) }), /does not match the prepared source/)
  assert.throws(() => refused({ components: ['web'] }), /Choose components/)
  assert.throws(() => refused({ out: all.out }), /Output already exists/)
  put(join(all.context, 'server/cmd/api/main.go'), 'package main\n\nfunc main() {}\n')
  assert.throws(() => refused({}), /Changed context input/)
  assert.equal(existsSync(join(root, 'refused')), false)
}, 180_000)

test('a Lambda zip holds the commit’s linux/arm64 bootstrap from the release executables and two builds of one commit are the same bytes', async () => {
  const { buildExecutables } = await import('./build-go.mjs')
  const { buildZip } = await import('./build-zip.mjs')
  // Two contexts of the same commit in different directories, the second built with an empty build cache.
  const cached = process.env.GOCACHE
  const builds = ['zip-a', 'zip-b'].map((name, index) => {
    const context = goContext(name, STUB_API)
    const executables = join(root, `${name}-executables`)
    if (index) process.env.GOCACHE = mkdtempSync(join(root, 'go-cache-'))
    try {
      buildExecutables({ context, revision, components: ['go-api'], out: executables })
    } finally {
      if (cached === undefined) delete process.env.GOCACHE
      else process.env.GOCACHE = cached
    }
    const out = join(root, `${name}.zip`)
    const proof = join(root, `${name}.json`)
    const result = buildZip({ context, executables, component: 'go-api', revision, out, proof })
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
    [first.result.platform, first.result.runtime, first.result.go, first.result.sourceCommit],
    ['linux/arm64', 'provided.al2023', GO_VERSION, revision]
  )
  // A changed context, another revision, an existing output, executables of another context or a component
  // that is not a zip packs nothing.
  const pack = (settings) =>
    buildZip({
      ...second,
      component: 'go-api',
      revision,
      out: join(root, 'x.zip'),
      proof: join(root, 'x.json'),
      ...settings,
    })
  assert.throws(() => pack({ revision: 'c'.repeat(40) }), /does not match the prepared source/)
  assert.throws(() => pack({ out: second.out }), /EEXIST/)
  assert.throws(() => pack({ component: 'worker' }), /Choose go-api/)
  const other = goContext('zip-c', STUB_API.replace('go %s %s', 'other %s %s'))
  assert.throws(() => pack({ context: other }), /not built from this context/)
  put(join(first.context, 'server/cmd/api/main.go'), 'package main\n\nfunc main() {}\n')
  assert.throws(
    () => pack({ context: first.context, executables: first.executables }),
    /Changed context input/
  )
  assert.equal(existsSync(join(root, 'x.zip')), false)
}, 180_000)

test('the builder builds with the Go release the executables require, and a developer’s Go settings change nothing', async () => {
  const { goEnvironment } = await import('./build-go.mjs')
  const { ZIPS } = await import('./build-zip.mjs')
  const { LAMBDA_PACKAGES } = await import('../../packages/infra/src/lambda-packages.ts')
  const { TOOLCHAINS } = await import('../../packages/infra/src/toolchains.ts')
  assert.equal(`go${TOOLCHAINS.go.version}`, GO_VERSION)
  const { engines, packageManager } = JSON.parse(
    readFileSync(new URL('../../package.json', import.meta.url), 'utf8')
  )
  assert.deepEqual([engines.bun, packageManager], [TOOLCHAINS.bun.version, `bun@${TOOLCHAINS.bun.version}`])
  // The Code Runtime image runs Milo's scripts on the same Bun.
  const image = readFileSync(join(ROOT, 'packages/runner/AgentCore.Dockerfile'), 'utf8')
  assert.ok(image.includes(TOOLCHAINS.bun.url) && image.includes(TOOLCHAINS.bun.sha256))
  assert.deepEqual(Object.keys(ZIPS), Object.keys(LAMBDA_PACKAGES))
  // A developer's own Go settings cannot change what is built; where modules come from may.
  const environment = goEnvironment({
    PATH: '/bin',
    GOFLAGS: '-race',
    GOEXPERIMENT: 'x',
    GOARCH: 'amd64',
    CGO_CFLAGS: '-O0',
    GOPROXY: 'https://proxy.example',
  })
  assert.deepEqual(environment, {
    PATH: '/bin',
    GOPROXY: 'https://proxy.example',
    CGO_ENABLED: '0',
    GOOS: 'linux',
    GOARCH: 'arm64',
    GOARM64: 'v8.0',
    GOFLAGS: '-mod=readonly',
    GOTOOLCHAIN: 'local',
    GOWORK: 'off',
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
      GoApiSourceCommit: commit,
      DeployStepsSourceCommit: stepsCommit,
    },
  }
  const calls = []
  const aws = async (...parts) => {
    calls.push(parts)
    return { ChecksumSHA256: digest }
  }
  const code = await packageDigests({ aws, bucket: 'builds', region, plan })
  // Each zip by the commit the plan pins it at.
  assert.deepEqual(code, { GoApiCodeSha256: digest, DeployStepsCodeSha256: digest })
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
  assert.deepEqual(calls, [
    head(`lambda/go-api/${commit}.zip`),
    head(`lambda/deploy-steps/${stepsCommit}.zip`),
  ])
  // A missing zip, or one stored without its SHA-256, stops the release.
  for (const answer of [
    () => Promise.reject(new Error('404')),
    async () => ({}),
    async () => ({ ChecksumSHA256: 'abc' }),
  ])
    await assert.rejects(packageDigests({ aws: answer, bucket: 'builds', region, plan }), /has no SHA-256/)
  // The digest is a Platform parameter, so a new zip publishes a new version even with nothing else changed.
  const webAcl = 'arn:aws:wafv2:us-east-1:123456789012:global/webacl/milo-cloudfront/0123abcd'
  const pinned = platformParameters({ plan, code, webAcl, deployed: null })
  assert.equal(pinned.GoApiCodeSha256, digest)
  const moved = platformParameters({
    plan,
    code: { ...code, GoApiCodeSha256: `${'R'.repeat(42)}w=` },
    webAcl,
    deployed: pinned,
  })
  assert.notEqual(moved.DeploymentDigest, pinned.DeploymentDigest)
  // An unchanged zip keeps its deployed digest.
  assert.equal(platformParameters({ plan, webAcl, deployed: pinned }).GoApiCodeSha256, digest)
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
  assert.deepEqual(builderVariables({ revision, images: [], zips: ['go-api'] }), [
    `name=MILO_REVISION,value=${revision},type=PLAINTEXT`,
    'name=MILO_ZIPS,value=go-api,type=PLAINTEXT',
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
  ])
    assert.ok(NOT_FOUND.test(answer), answer)
  assert.ok(
    !NOT_FOUND.test('An error occurred (AccessDeniedException) when calling the GetRepository operation')
  )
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

test('the CDK environment is created only when CloudFormation answers that there is none', async () => {
  const run = async (find) => {
    const cdkCalls = []
    const result = await ensureCdkEnvironment({
      find,
      cdk: async (...parts) => cdkCalls.push(parts),
      account,
      region,
      context: ['-c', 'milo:namespace=milo'],
    }).catch((error) => error)
    return { result, cdkCalls }
  }
  assert.deepEqual((await run(async () => ({ Stacks: [{}] }))).cdkCalls, [])
  assert.deepEqual((await run(async () => null)).cdkCalls, [
    ['bootstrap', `aws://${account}/${region}`, '-c', 'milo:namespace=milo'],
  ])
  // A denied or throttled read says nothing about the environment, so an existing one is never bootstrapped over.
  const denied = await run(async () => {
    throw new Error('AccessDenied')
  })
  assert.match(denied.result.message, /AccessDenied/)
  assert.deepEqual(denied.cdkCalls, [])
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

/**
 * An update of an installation whose every component already runs the commit, against recorded AWS, CDK and local
 * calls, so nothing is built. `dirty` is what git reports as changed, `alarms` the described rollback alarms,
 * `table` the DynamoDB table to adopt, `ready` whether the Code Runtime answers ready.
 */
async function installationUpdate({
  argv = [],
  dirty = '',
  alarms = [],
  table = null,
  ready = true,
  changes = {},
} = {}) {
  const { deploy } = await import('./deploy.mjs')
  const { COMMIT_PARAMETERS } = await import('./deploy/rules.mjs')
  const calls = []
  const output = []
  const deployed = {
    MiloFoundation: { Outputs: { BuildSourceBucket: 'sources', CanonicalTableName: 'canonical' } },
    MiloEdge: { Outputs: { WebAclArn: 'web-acl-arn' } },
    MiloPlatform: {
      Parameters: Object.fromEntries(Object.values(COMMIT_PARAMETERS).map((key) => [key, revision])),
      Outputs: { PublicUrl: 'https://milo.example', CodeRuntimeArn: 'runtime-arn' },
    },
  }
  const answer = async (...parts) => {
    calls.push(parts)
    const action = parts.slice(0, 2).join(' ')
    const name = parts[parts.indexOf('--stack-name') + 1]
    if (action === 'sts get-caller-identity') return { Account: account }
    if (action === 'cloudformation describe-stacks') {
      if (name === 'CDKToolkit') return { Stacks: [{}] }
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
        TemplateBody: {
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
    if (action === 's3api head-object') return { ChecksumSHA256: `${'A'.repeat(43)}=` }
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

test('an installation update deploys Foundation and Edge before Platform and checks the Code Runtime last', async () => {
  const { result, calls, executed } = await installationUpdate({
    alarms: [described('milo-go-api-errors')],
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
  assert.ok(calls[platform].includes(described('milo-go-api-errors').AlarmArn))
  assert.ok(!calls.some((parts) => parts.includes('bootstrap')))
})

test('an installation update stops before it changes any stack when a precondition fails', async () => {
  for (const [name, options, message] of [
    ['uncommitted changes', { dirty: ' M server/go.mod\n' }, /Commit or stash/],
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
