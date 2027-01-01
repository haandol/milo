import { Match, Template } from 'aws-cdk-lib/assertions'
import { beforeAll, describe, expect, it } from 'vitest'
import { PlatformStack } from '../src/platform-stack.js'
import { EdgeStack } from '../src/edge-stack.js'
import { FoundationStack } from '../src/foundation-stack.js'
import { testApp } from './support/app.js'
import { PRICE_PARAMETERS } from '../src/config.js'

type Resource = {
  Type: string
  Properties: Record<string, unknown>
  DeletionPolicy?: string
  UpdateReplacePolicy?: string
  DependsOn?: string[]
  Condition?: string
}
type Statement = {
  Effect: string
  Action: string | string[]
  Resource: unknown
  Principal?: unknown
  Condition?: Record<string, unknown>
}
type Document = { Statement: Statement[] }
type Synthesized = {
  Resources: Record<string, Resource>
  Parameters: Record<string, Record<string, unknown>>
  Conditions?: Record<string, unknown>
  Outputs?: Record<string, { Value: unknown; Export?: { Name: string } }>
}
let template: Template
let edgeTemplate: Template
let body: Synthesized
let foundationOutputs: Synthesized['Outputs']
let missing: unknown[] | undefined

beforeAll(() => {
  const app = testApp('assertions')
  const config = {
    namespace: 'milo',
    region: 'us-east-1',
    model: 'global.openai.gpt-6.1-sol',
  }
  const foundation = new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
  const platform = new PlatformStack(app, 'MiloPlatform', {
    config,
    foundation,
    env: { region: config.region },
  })
  const edge = new EdgeStack(app, 'MiloEdge', { namespace: config.namespace, env: { region: 'us-east-1' } })
  // Template.fromStack checks the full dependency graph for CloudFormation cycles.
  const foundationBody = Template.fromStack(foundation).toJSON() as Synthesized
  foundationOutputs = foundationBody.Outputs
  const platformBody = Template.fromStack(platform).toJSON() as Synthesized
  const exports = new Map(
    Object.values(foundationBody.Outputs ?? {})
      .filter((output) => output.Export)
      .map((output) => [output.Export!.Name, output.Value])
  )
  // Resolve only intra-assembly exports so assertions cover the complete deployed permission graph.
  const resolved = JSON.parse(JSON.stringify(platformBody), (_key, value: unknown) => {
    if (value && typeof value === 'object' && 'Fn::ImportValue' in value) {
      const name = (value as { 'Fn::ImportValue': string })['Fn::ImportValue']
      if (!exports.has(name)) throw new Error(`Unresolved assembly export ${name}`)
      return exports.get(name)
    }
    return value
  }) as Synthesized
  template = Template.fromJSON({
    Resources: { ...foundationBody.Resources, ...resolved.Resources },
    Parameters: { ...foundationBody.Parameters, ...resolved.Parameters },
    Conditions: { ...foundationBody.Conditions, ...resolved.Conditions },
  })
  edgeTemplate = Template.fromStack(edge)
  body = template.toJSON() as Synthesized
  missing = app.synth().manifest.missing
  expect(foundation.dependencies).not.toContain(platform)
  expect(platform.dependencies).toContain(foundation)
})

function resources(type: string): [string, Resource][] {
  return Object.entries(body.Resources).filter(([, resource]) => resource.Type === type)
}

function roleId(prefix: string): string {
  const found = resources('AWS::IAM::Role').find(([id]) => id.startsWith(prefix))
  if (!found) throw new Error(`Missing role ${prefix}`)
  return found[0]
}

function statementsFor(prefix: string): Statement[] {
  const id = roleId(prefix)
  const role = body.Resources[id]!
  expect(role.Properties.ManagedPolicyArns).toBeUndefined()
  expect(role.Properties.Policies).toBeUndefined()
  return resources('AWS::IAM::Policy')
    .filter(([, policy]) => JSON.stringify(policy.Properties.Roles).includes(`"Ref":"${id}"`))
    .flatMap(([, policy]) => (policy.Properties.PolicyDocument as Document).Statement)
}

const actions = (statements: Statement[]) => [...new Set(statements.flatMap((s) => s.Action))].sort()
const controlEnvironment = (id: string) =>
  (body.Resources[id]!.Properties.Environment as { Variables: Record<string, unknown> }).Variables
const serialized = (value: unknown) => JSON.stringify(value)

/** Evaluate the small intrinsic subset used in ECR URIs with synthetic, account-neutral inputs. */
function imageValue(value: unknown): string {
  if (typeof value === 'string') return value
  const expression = value as Record<string, unknown>
  if ('Ref' in expression) {
    const name = String(expression.Ref)
    if (name === 'AWS::URLSuffix') return 'amazonaws.com'
    if (name.endsWith('SourceCommit'))
      return ({ WorkerSourceCommit: 'b', RuntimeSourceCommit: 'c' } as Record<string, string>)[name]!.repeat(
        40
      )
    const repository = body.Resources[name]!
    expect(repository.Type).toBe('AWS::ECR::Repository')
    return repository.Properties.RepositoryName as string
  }
  if ('Fn::GetAtt' in expression) {
    const [id, attribute] = expression['Fn::GetAtt'] as string[]
    expect(attribute).toBe('Arn')
    return `arn:aws:ecr:us-east-1:account:repository/${imageValue({ Ref: id })}`
  }
  if ('Fn::Join' in expression) {
    const [delimiter, values] = expression['Fn::Join'] as [string, unknown[]]
    return values.map(imageValue).join(delimiter)
  }
  const [index, split] = expression['Fn::Select'] as [number, { 'Fn::Split': [string, unknown] }]
  const [delimiter, input] = split['Fn::Split']
  return imageValue(input).split(delimiter)[index]!
}

describe('canonical data and task isolation', () => {
  it('qualifies account-global CloudFront policies by region so installations in other regions coexist', () => {
    template.hasResourceProperties('AWS::CloudFront::OriginRequestPolicy', {
      OriginRequestPolicyConfig: Match.objectLike({ Name: 'milo-us-east-1-api-origin' }),
    })
    for (const name of ['milo-us-east-1-web', 'milo-us-east-1-api'])
      template.hasResourceProperties('AWS::CloudFront::OriginAccessControl', {
        OriginAccessControlConfig: Match.objectLike({ Name: name }),
      })
  })
  it('pins the Code Runtime to V2 with its lifecycle bindings and no separately pinned endpoint', () => {
    // The Code Runtime is the only AgentCore runtime: nothing resident coordinates the work.
    expect(resources('AWS::BedrockAgentCore::Runtime').map(([id]) => id)).toEqual(['CodeRuntime'])
    template.allResourcesProperties('AWS::BedrockAgentCore::Runtime', {
      PlatformVersion: 'V2',
      LifecycleConfiguration: { MaxLifetime: 28_800, IdleRuntimeSessionTimeout: 60 },
    })
    // Callers use AgentCore's default endpoint, so a release never waits for a second endpoint update.
    expect(resources('AWS::BedrockAgentCore::RuntimeEndpoint')).toHaveLength(0)
  })

  it('lets an operator pause the dispatcher schedule and change notifications', () => {
    expect(body.Parameters.DispatchEnabled).toMatchObject({
      Default: 'true',
      AllowedValues: ['true', 'false'],
    })
    expect(body.Conditions?.DispatchIsEnabled).toEqual({
      'Fn::Equals': [{ Ref: 'DispatchEnabled' }, 'true'],
    })
    const state = { 'Fn::If': ['DispatchIsEnabled', 'ENABLED', 'DISABLED'] }
    expect(body.Resources.DispatchSchedule!.Properties.State).toEqual(state)
    expect(body.Resources.DispatchOnChange!.Properties.State).toEqual(state)
    expect(body.Resources.DispatchOnConductorEnd!.Properties.State).toEqual(state)
  })

  it('mounts per-session storage on the Code Runtime only when an operator enables it, and shares none', () => {
    expect(body.Parameters.WorkspaceSessionStorage).toMatchObject({
      Default: 'disabled',
      AllowedValues: ['enabled', 'disabled'],
    })
    expect(body.Conditions?.WorkspaceSessionStorageIsEnabled).toEqual({
      'Fn::Equals': [{ Ref: 'WorkspaceSessionStorage' }, 'enabled'],
    })
    const code = body.Resources.CodeRuntime!.Properties as Record<string, unknown>
    expect(code.FilesystemConfigurations).toEqual({
      'Fn::If': [
        'WorkspaceSessionStorageIsEnabled',
        [{ SessionStorage: { MountPath: '/mnt/milo' } }],
        { Ref: 'AWS::NoValue' },
      ],
    })
    expect((code.EnvironmentVariables as Record<string, unknown>).MILO_WORKSPACE_CACHE).toEqual({
      'Fn::If': ['WorkspaceSessionStorageIsEnabled', '/mnt/milo', ''],
    })
    // No shared file system (EFS or S3 Files) is mounted on the runtime or any control step.
    for (const name of ['CodeRuntime', 'DispatcherFunction', 'ConductorStepFunction'])
      expect(JSON.stringify(body.Resources[name]!.Properties)).not.toMatch(
        /EfsAccessPoint|S3FilesAccessPoint|FileSystemConfigs/
      )
  })

  it('retains the canonical table with deletion protection, versioned private buckets, secrets and immutable repositories, and has no queue', () => {
    template.hasResourceProperties('AWS::DynamoDB::Table', { DeletionProtectionEnabled: true })
    for (const type of [
      'AWS::DynamoDB::Table',
      'AWS::S3::Bucket',
      'AWS::SecretsManager::Secret',
      'AWS::ECR::Repository',
    ]) {
      // The installation agent's password is a credential the installation recreates, removed with the agent.
      for (const [, resource] of resources(type).filter(([id]) => id !== 'InstallationAgentPassword')) {
        // Fixed-name secrets and repositories go only when the create that made them rolls back, so a failed
        // first installation does not block the next one with an existing name.
        const fixedName = type === 'AWS::SecretsManager::Secret' || type === 'AWS::ECR::Repository'
        expect(resource.DeletionPolicy).toBe(fixedName ? 'RetainExceptOnCreate' : 'Retain')
        expect(resource.UpdateReplacePolicy).toBe('Retain')
      }
    }
    const functionLogs = resources('AWS::Logs::LogGroup').filter(([, group]) =>
      String(group.Properties.LogGroupName).startsWith('/aws/lambda/')
    )
    expect(functionLogs.length).toBeGreaterThan(0)
    for (const [, group] of functionLogs) {
      expect(group.DeletionPolicy).toBe('RetainExceptOnCreate')
      expect(group.UpdateReplacePolicy).toBe('Retain')
    }
    template.allResourcesProperties('AWS::S3::Bucket', {
      VersioningConfiguration: { Status: 'Enabled' },
      PublicAccessBlockConfiguration: {
        BlockPublicAcls: true,
        BlockPublicPolicy: true,
        IgnorePublicAcls: true,
        RestrictPublicBuckets: true,
      },
      OwnershipControls: { Rules: [{ ObjectOwnership: 'BucketOwnerEnforced' }] },
      BucketEncryption: Match.anyValue(),
      WebsiteConfiguration: Match.absent(),
    })
    template.allResourcesProperties('AWS::ECR::Repository', {
      ImageTagMutability: 'IMMUTABLE',
      ImageScanningConfiguration: { ScanOnPush: true },
    })
    // Each repository keeps only its most recently pushed images, enough that the deployed image and the one
    // a rollback returns to are never expired; nothing else expires an image.
    for (const [, repository] of resources('AWS::ECR::Repository'))
      expect(
        JSON.parse(
          (repository.Properties.LifecyclePolicy as { LifecyclePolicyText: string }).LifecyclePolicyText
        )
      ).toEqual({
        rules: [
          {
            rulePriority: 1,
            description: 'Keeps the 20 most recently pushed images.',
            selection: { tagStatus: 'any', countType: 'imageCountMoreThan', countNumber: 20 },
            action: { type: 'expire' },
          },
        ],
      })
    // Nothing hands work over through a queue: the dispatcher reads canonical state.
    expect(resources('AWS::SQS::Queue')).toEqual([])
  })

  it('generates the control AES key without provisioning an OpenAI credential', () => {
    expect(body.Resources.DataSecret!.Properties.GenerateSecretString).toEqual({
      PasswordLength: 64,
      ExcludeUppercase: true,
      ExcludePunctuation: true,
      ExcludeCharacters: 'ghijklmnopqrstuvwxyz',
      RequireEachIncludedType: false,
    })
    expect(body.Resources.DataSecret!.Properties.SecretString).toBeUndefined()
    expect(body.Resources.ModelSecret).toBeUndefined()
    // Besides it, only the installation agent's password, which exists only while the agent is enabled.
    expect(
      resources('AWS::SecretsManager::Secret')
        .map(([id]) => id)
        .sort()
    ).toEqual(['DataSecret', 'InstallationAgentPassword'])
    expect(body.Resources.InstallationAgentPassword!.Condition).toBe('InstallationAgentIsEnabled')
  })

  it('limits Code Runtime to its image, logs and the selected Bedrock model', () => {
    const code = statementsFor('CodeRuntimeRole')
    expect(actions(code)).toEqual(
      [
        'ecr:BatchCheckLayerAvailability',
        'ecr:BatchGetImage',
        'ecr:GetAuthorizationToken',
        'ecr:GetDownloadUrlForLayer',
        'logs:CreateLogGroup',
        'logs:CreateLogStream',
        'logs:DescribeLogStreams',
        'logs:PutLogEvents',
        'bedrock:InvokeModel',
        'bedrock:InvokeModelWithResponseStream',
        'bedrock:GetInferenceProfile',
      ].sort()
    )
    const model = code.filter((s) => actions([s]).some((action) => action.startsWith('bedrock:')))
    expect(serialized(model)).toContain('global.openai.gpt-6.1-sol')
    expect(serialized(model)).toContain('foundation-model/openai.gpt-6.1-sol')
    expect(serialized(model)).toContain('project/default')
    expect(actions(code)).not.toContain('secretsmanager:GetSecretValue')
    for (const statement of code.filter((s) => serialized(s.Action).includes('ecr:BatchGetImage'))) {
      expect(serialized(statement.Resource)).toContain('RuntimeRepository')
      expect(serialized(statement.Resource)).not.toContain('WorkerRepository')
    }
    expect(code.filter((s) => s.Resource === '*').map((s) => s.Action)).toEqual(['ecr:GetAuthorizationToken'])
    expect(serialized(code)).not.toMatch(
      /CanonicalStore|DataSecret|Artifacts|execute-api|bedrock-agentcore:Invoke/
    )
  })

  it('lets neither the API nor the control steps invoke any model', () => {
    // A ticket's review is its analysis in a runtime session: the API and the control steps call no model.
    for (const role of ['ApiRole', 'WorkerRole']) {
      const statements = statementsFor(role)
      expect(actions(statements).filter((action) => action === '*' || action.startsWith('bedrock:'))).toEqual(
        []
      )
    }
  })

  it('gives only the API and the control steps canonical access, and nothing queue access', () => {
    for (const role of ['ApiRole', 'WorkerRole']) {
      const statements = statementsFor(role)
      expect(actions(statements)).toContain('dynamodb:UpdateItem')
      expect(
        serialized(statements.find((s) => serialized(s.Action).includes('dynamodb:'))!.Resource)
      ).toContain('CanonicalStore')
      expect(statements.find((s) => s.Action === 'secretsmanager:GetSecretValue')!.Resource).toEqual({
        Ref: 'DataSecret',
      })
      expect(serialized(statements)).not.toContain('ModelSecret')
      for (const s3 of statements.filter((s) =>
        actions([s]).some((action) => action.startsWith('s3:') && action !== 's3:ListBucket')
      )) {
        expect(serialized(s3.Resource)).toContain('/jobs/*')
        expect(serialized(s3.Resource)).toContain('/canonical/*')
        expect(actions([s3])).not.toContain('s3:DeleteObject')
      }
    }
    for (const role of ['ApiRole', 'WorkerRole', 'CodeRuntimeRole'])
      expect(actions(statementsFor(role)).filter((action) => action.startsWith('sqs:'))).toEqual([])
    // Operator telemetry: both write OTLP data; only the API reads metrics back for the dashboard.
    for (const role of ['ApiRole', 'WorkerRole'])
      expect(actions(statementsFor(role))).toEqual(
        expect.arrayContaining([
          'cloudwatch:PutMetricData',
          'xray:PutTraceSegments',
          'xray:PutTelemetryRecords',
        ])
      )
    expect(actions(statementsFor('ApiRole'))).toEqual(
      expect.arrayContaining(['cloudwatch:GetMetricData', 'cloudwatch:ListMetrics'])
    )
    expect(actions(statementsFor('WorkerRole'))).not.toContain('cloudwatch:GetMetricData')
    expect(
      actions(statementsFor('CodeRuntimeRole')).filter((action) => /^(cloudwatch|xray):/.test(action))
    ).toEqual([])
  })

  it('lets only the control steps start and list conductors, and the Code Runtime none of the control plane', () => {
    const conductors = statementsFor('WorkerRole').filter((s) =>
      actions([s]).some((action) => action.startsWith('states:'))
    )
    expect(conductors).toHaveLength(1)
    expect(actions(conductors)).toEqual(['states:ListExecutions', 'states:StartExecution'])
    expect(serialized(conductors[0]!.Resource)).toContain(':stateMachine:milo-conductor')
    expect(serialized(conductors[0]!.Resource)).not.toContain('*')
    // The API may only announce changes, and only as the control source.
    const announce = statementsFor('ApiRole').filter((s) => actions([s]).some((a) => a.startsWith('events:')))
    expect(announce).toHaveLength(1)
    expect(announce[0]).toMatchObject({
      Action: 'events:PutEvents',
      Condition: { StringEquals: { 'events:source': 'milo.control' } },
    })
    expect(serialized(announce[0]!.Resource)).toContain(':event-bus/default')
    // The control steps may announce the same way, so a scheduled pass hands its long jobs to a pass of their own.
    const handOff = statementsFor('WorkerRole').filter((s) =>
      actions([s]).some((a) => a.startsWith('events:'))
    )
    expect(handOff).toHaveLength(1)
    expect(handOff[0]).toMatchObject({
      Action: 'events:PutEvents',
      Condition: { StringEquals: { 'events:source': 'milo.control' } },
    })
    expect(serialized(handOff[0]!.Resource)).toContain(':event-bus/default')
    expect(actions(statementsFor('ApiRole')).filter((action) => action.startsWith('states:'))).toEqual([])
    // A work session's identity can neither advance a state machine, create a schedule nor emit an event.
    expect(
      actions(statementsFor('CodeRuntimeRole')).filter((action) =>
        /^(states|scheduler|events|lambda):/.test(action)
      )
    ).toEqual([])
    // The state machine and the schedule each invoke exactly one alias.
    expect(actions(statementsFor('ConductorMachineRole'))).toEqual(['lambda:InvokeFunction'])
    expect(serialized(statementsFor('ConductorMachineRole')[0]!.Resource)).toContain('ConductorStepAlias')
    expect(actions(statementsFor('DispatchScheduleRole'))).toEqual(['lambda:InvokeFunction'])
    expect(serialized(statementsFor('DispatchScheduleRole')[0]!.Resource)).toContain('DispatcherAlias')
  })

  it('allows only API and Worker to list the artifact bucket under the jobs namespace', () => {
    const bucket = resources('AWS::S3::Bucket').find(([id]) => id.startsWith('Artifacts'))![0]
    for (const role of ['ApiRole', 'WorkerRole']) {
      const listing = statementsFor(role).filter((statement) =>
        actions([statement]).includes('s3:ListBucket')
      )
      expect(listing).toEqual([
        {
          Effect: 'Allow',
          Action: 's3:ListBucket',
          Resource: { 'Fn::GetAtt': [bucket, 'Arn'] },
          Condition: { StringLike: { 's3:prefix': ['jobs/*'] } },
        },
      ])
      expect(actions(statementsFor(role))).not.toContain('s3:ListBucketVersions')
    }
    for (const role of ['CodeRuntimeRole', 'ConductorMachineRole', 'DispatchScheduleRole']) {
      expect(actions(statementsFor(role)).filter((action) => action.startsWith('s3:'))).toEqual([])
    }
    const grants = resources('AWS::IAM::Policy').filter(([, policy]) =>
      actions((policy.Properties.PolicyDocument as Document).Statement).includes('s3:ListBucket')
    )
    expect(grants).toHaveLength(1)
    expect(grants[0]![1].Properties.Roles).toEqual([
      { Ref: roleId('ApiRole') },
      { Ref: roleId('WorkerRole') },
    ])
  })

  it('restricts role assumption to the services that use each role in this account', () => {
    const trust = (role: string) =>
      (body.Resources[roleId(role)]!.Properties.AssumeRolePolicyDocument as Document).Statement
    const code = trust('CodeRuntimeRole')
    expect(code).toHaveLength(1)
    expect(code[0]!.Principal).toEqual({ Service: 'bedrock-agentcore.amazonaws.com' })
    expect(code[0]!.Condition).toMatchObject({
      StringEquals: { 'aws:SourceAccount': { Ref: 'AWS::AccountId' } },
    })
    expect(serialized(code[0]!.Condition)).toContain(':runtime/*')
    // The control steps are Lambda functions; their state machine and schedule are this account's own.
    expect(trust('WorkerRole').map((statement) => statement.Principal)).toEqual([
      { Service: 'lambda.amazonaws.com' },
    ])
    for (const [role, service] of [
      ['ConductorMachineRole', 'states.amazonaws.com'],
      ['DispatchScheduleRole', 'scheduler.amazonaws.com'],
    ] as const) {
      expect(trust(role)).toHaveLength(1)
      expect(trust(role)[0]).toMatchObject({
        Principal: { Service: service },
        Condition: { StringEquals: { 'aws:SourceAccount': { Ref: 'AWS::AccountId' } } },
      })
    }
    expect(
      resources('AWS::BedrockAgentCore::Runtime').every(([, r]) => !r.Properties.AuthorizerConfiguration)
    ).toBe(true)
    expect(Object.values(body.Resources).some((r) => /BedrockAgentCore.*Policy/.test(r.Type))).toBe(false)
  })
})

describe('immutable deployment and parent environment', () => {
  it("binds the API's address and sign-in records and each control step to the exact synthesized resources", () => {
    const api = (body.Resources.ApiFunction!.Properties.Environment as { Variables: Record<string, unknown> })
      .Variables
    // The API reads the installation's address and sign-in client from records, which the distribution and the client
    // it fronts are declared after; it holds no gateway or signer trust of its own.
    expect(api.MILO_PUBLIC_URL_PARAMETER).toBe('/milo/console/public-url')
    expect(api.MILO_COGNITO_CLIENT_ID_PARAMETER).toBe('/milo/console/client-id')
    for (const key of Object.keys(api))
      expect(key).not.toMatch(/GATEWAY|SIGNER|^MILO_PUBLIC_URL$|^MILO_COGNITO_CLIENT_ID$/)
    for (const id of ['DispatcherFunction', 'ConductorStepFunction']) {
      const control = (body.Resources[id]!.Properties.Environment as { Variables: Record<string, unknown> })
        .Variables
      expect(control.MILO_CONFIGURATION_REVISION).toEqual({ Ref: 'ConfigurationSourceCommit' })
      expect(control.MILO_REVISION).toEqual({ Ref: 'WorkerSourceCommit' })
      expect(serialized(control.MILO_CONDUCTOR_STATE_MACHINE_ARN)).toContain(':stateMachine:milo-conductor')
      expect(control.HOME).toBe('/tmp')
    }
    expect(body.Resources.ConductorMachine!.Properties.StateMachineName).toBe('milo-conductor')
  })

  it('exposes reviewed provider origins only to the API and control steps without provider IAM grants', () => {
    expect(body.Parameters.ProviderOrigins!.Default).toBe('https://api.github.com,https://api.linear.app')
    const api = (body.Resources.ApiFunction!.Properties.Environment as { Variables: Record<string, unknown> })
      .Variables
    const worker = controlEnvironment('ConductorStepFunction')
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    // The reviewed origins plus the operating Region's CodeCommit, CodeBuild and IAM endpoints, whatever the Region.
    const region = 'us-east-1'
    const origins = {
      'Fn::Join': [
        ',',
        [
          { Ref: 'ProviderOrigins' },
          `https://codecommit.${region}.amazonaws.com,https://codebuild.${region}.amazonaws.com,https://iam.amazonaws.com`,
        ],
      ],
    }
    expect(api.MILO_PROVIDER_ORIGINS).toEqual(origins)
    expect(worker.MILO_PROVIDER_ORIGINS).toEqual(origins)
    expect(controlEnvironment('DispatcherFunction').MILO_PROVIDER_ORIGINS).toEqual(origins)
    expect(runtime.MILO_PROVIDER_ORIGINS).toBeUndefined()
    // Provider data (CloudWatch alarms included) never comes through an IAM grant of the execution roles.
    // The only CloudWatch actions are Milo's own operator telemetry: OTLP writes, and metric reads for the
    // API's dashboard.
    const telemetryWrite = {
      Effect: 'Allow',
      Action: ['cloudwatch:PutMetricData', 'xray:PutTraceSegments', 'xray:PutTelemetryRecords'],
      Resource: '*',
    }
    const telemetryRead = {
      Effect: 'Allow',
      Action: ['cloudwatch:GetMetricData', 'cloudwatch:ListMetrics'],
      Resource: '*',
    }
    const ordered = (values: unknown[]) =>
      [...values].sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)))
    for (const role of ['ApiRole', 'WorkerRole'])
      expect(
        ordered(
          statementsFor(role).filter((statement) =>
            actions([statement]).some((action) => /^(?:cloudwatch|sts):/.test(action))
          )
        )
      ).toEqual(
        ordered([
          ...(role === 'ApiRole' ? [telemetryRead] : []),
          telemetryWrite,
          {
            Effect: 'Allow',
            Action: 'sts:AssumeRole',
            Resource: { 'Fn::Split': [',', { Ref: 'SourceRoleArns' }] },
          },
        ])
      )
  })

  it('passes the operator concurrency, default 10 and bounded, to the control steps only', () => {
    expect(body.Parameters.Concurrency).toMatchObject({
      Type: 'Number',
      Default: 10,
      MinValue: 1,
      MaxValue: 50,
    })
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    for (const id of ['DispatcherFunction', 'ConductorStepFunction'])
      expect(controlEnvironment(id).MILO_CONCURRENCY).toEqual({ Ref: 'Concurrency' })
    expect(runtime.MILO_CONCURRENCY).toBeUndefined()
  })

  it('passes the daily token limit, default 400,000,000 and bounded, to the control steps only', () => {
    expect(body.Parameters.DailyTokenLimit).toMatchObject({
      Type: 'Number',
      Default: 400_000_000,
      MinValue: 1,
      MaxValue: 1_000_000_000_000,
    })
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    for (const id of ['DispatcherFunction', 'ConductorStepFunction'])
      expect(controlEnvironment(id).MILO_DAILY_TOKEN_LIMIT).toEqual({ Ref: 'DailyTokenLimit' })
    expect(runtime.MILO_DAILY_TOKEN_LIMIT).toBeUndefined()
  })

  it('passes the canary project, empty by default, to the control steps only', () => {
    expect(body.Parameters.CanaryProject).toMatchObject({ Type: 'String', Default: '' })
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    for (const id of ['DispatcherFunction', 'ConductorStepFunction'])
      expect(controlEnvironment(id).MILO_CANARY_PROJECT).toEqual({ Ref: 'CanaryProject' })
    expect(runtime.MILO_CANARY_PROJECT).toBeUndefined()
    expect(JSON.stringify(body.Resources.ApiFunction!.Properties)).not.toContain('MILO_CANARY_PROJECT')
  })

  it('passes the four prices, empty by default, to the API and the control steps only', () => {
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    const api = (body.Resources.ApiFunction!.Properties.Environment as { Variables: Record<string, unknown> })
      .Variables
    for (const [name, price] of Object.entries(PRICE_PARAMETERS)) {
      // No default price: an installation estimates no amount until the operator sets all four.
      expect(body.Parameters[name]).toMatchObject({ Type: 'String', Default: '' })
      const pattern = new RegExp(String(body.Parameters[name]!.AllowedPattern))
      for (const valid of ['', '0', '2.5', '0.000000001']) expect(pattern.test(valid)).toBe(true)
      for (const invalid of ['-1', '1e3', 'abc', '1.', '.5', '1,5']) expect(pattern.test(invalid)).toBe(false)
      expect(api[price.environment]).toEqual({ Ref: name })
      for (const id of ['DispatcherFunction', 'ConductorStepFunction'])
        expect(controlEnvironment(id)[price.environment]).toEqual({ Ref: name })
      expect(runtime[price.environment]).toBeUndefined()
    }
  })

  it('lets only the API and control steps assume reviewed source roles, and only when an operator lists them', () => {
    expect(body.Parameters.SourceRoleArns!.Default).toBe('')
    const pattern = new RegExp(String(body.Parameters.SourceRoleArns!.AllowedPattern))
    expect(pattern.test('')).toBe(true)
    expect(
      pattern.test('arn:aws:iam::123456789012:role/milo-source,arn:aws:iam::210987654321:role/a/b')
    ).toBe(true)
    for (const invalid of ['*', 'arn:aws:iam::123456789012:role/*', 'arn:aws:iam::*:role/x', 'x,'])
      expect(pattern.test(invalid)).toBe(false)
    const delegation = resources('AWS::IAM::Policy').filter(([, policy]) =>
      actions((policy.Properties.PolicyDocument as Document).Statement).includes('sts:AssumeRole')
    )
    expect(delegation).toHaveLength(1)
    expect((delegation[0]![1] as Resource & { Condition?: string }).Condition).toBe('SourceRolesConfigured')
    expect(body.Conditions!.SourceRolesConfigured).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: 'SourceRoleArns' }, ''] }],
    })
    expect(delegation[0]![1].Properties.Roles).toEqual([
      { Ref: roleId('ApiRole') },
      { Ref: roleId('WorkerRole') },
    ])
    // The operator names exactly these two in a source role's trust policy; Foundation reports their ARNs.
    expect(foundationOutputs!.ApiRoleArn!.Value).toEqual({ 'Fn::GetAtt': [roleId('ApiRole'), 'Arn'] })
    expect(foundationOutputs!.WorkerRoleArn!.Value).toEqual({ 'Fn::GetAtt': [roleId('WorkerRole'), 'Arn'] })
    for (const role of ['CodeRuntimeRole', 'ConductorMachineRole', 'DispatchScheduleRole'])
      expect(actions(statementsFor(role)).filter((action) => action.startsWith('sts:'))).toEqual([])
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    expect(serialized(runtime)).not.toContain('SourceRoleArns')
  })

  it('bootstraps operators only from the API subject parameter and the created first operator, granting no group privilege', () => {
    expect(body.Parameters.OperatorSubjects!.Default).toBe('')
    const pattern = new RegExp(body.Parameters.OperatorSubjects!.AllowedPattern as string)
    expect(pattern.test('')).toBe(true)
    expect(pattern.test('subject-one,subject-two')).toBe(true)
    expect(pattern.test('subject-one,,subject-two')).toBe(false)
    expect(
      (body.Resources.ApiFunction!.Properties.Environment as { Variables: Record<string, unknown> }).Variables
        .MILO_OPERATOR_SUBJECTS
    ).toEqual({
      'Fn::Join': [
        ',',
        [
          { Ref: 'OperatorSubjects' },
          { 'Fn::If': ['OperatorEmailGiven', { 'Fn::GetAtt': ['OperatorBootstrap', 'Sub'] }, ''] },
        ],
      ],
    })
    // The first operator is created only when the installation names one, with no invitation sent.
    expect(body.Parameters.OperatorEmail!.Default).toBe('')
    const bootstrap = body.Resources.OperatorBootstrap!
    expect(bootstrap.Condition).toBe('OperatorEmailGiven')
    expect(bootstrap.Properties).toMatchObject({
      email: { Ref: 'OperatorEmail' },
      parameterName: '/milo/operator/initial-password',
    })
    const role = roleId('OperatorBootstrapFunctionServiceRole')
    expect(body.Resources[role]!.Condition).toBe('OperatorEmailGiven')
    const grants = resources('AWS::IAM::Policy')
      .filter(([, policy]) => serialized(policy.Properties.Roles).includes(`"Ref":"${role}"`))
      .flatMap(([, policy]) => (policy.Properties.PolicyDocument as Document).Statement)
    expect(actions(grants)).toEqual([
      'cognito-idp:AdminCreateUser',
      'cognito-idp:AdminGetUser',
      'logs:CreateLogStream',
      'logs:PutLogEvents',
      'ssm:PutParameter',
    ])
    expect(serialized(grants)).toContain('parameter/milo/operator/initial-password')
    expect(
      (body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>)
        .MILO_OPERATOR_SUBJECTS
    ).toBeUndefined()
    for (const id of ['DispatcherFunction', 'ConductorStepFunction'])
      expect(controlEnvironment(id).MILO_OPERATOR_SUBJECTS).toBeUndefined()
    template.resourceCountIs('AWS::Cognito::UserPoolGroup', 0)
  })

  it('requires exact 40-hex image/configuration commits and pairs every image with its own repository', () => {
    // The control steps run from images, so no release names a zip of theirs.
    for (const name of ['DispatcherSourceCommit', 'DispatcherCodeSha256', 'ConductorStepSourceCommit'])
      expect(body.Parameters[name], name).toBeUndefined()
    for (const name of ['Worker', 'Runtime', 'Configuration', 'Api']) {
      expect(body.Parameters[`${name}SourceCommit`]).toMatchObject({
        Type: 'String',
        AllowedPattern: '^[a-f0-9]{40}$',
      })
      expect(body.Parameters[`${name}SourceCommit`]!.Default).toBeUndefined()
      const pattern = new RegExp(body.Parameters[`${name}SourceCommit`]!.AllowedPattern as string)
      expect(pattern.test('a'.repeat(40))).toBe(true)
      for (const invalid of ['latest', 'main', 'a'.repeat(39), 'a'.repeat(41), 'A'.repeat(40)])
        expect(pattern.test(invalid)).toBe(false)
    }
    for (const [id, component] of [
      ['DispatcherFunction', 'Worker'],
      ['ConductorStepFunction', 'Worker'],
      ['CodeRuntime', 'Runtime'],
    ]) {
      const properties = body.Resources[id!]!.Properties
      const artifact = serialized(properties.Code ?? properties.AgentRuntimeArtifact)
      expect(artifact).toContain(`"Ref":"${component}SourceCommit"`)
      expect(artifact).toContain(`${component}Repository`)
      expect(artifact).not.toMatch(/:latest|:main|DockerImageAsset|asset\./)
      const uri =
        (properties.Code as { ImageUri: unknown } | undefined)?.ImageUri ??
        (properties.AgentRuntimeArtifact as { ContainerConfiguration: { ContainerUri: unknown } })
          .ContainerConfiguration.ContainerUri
      const commit = ({ Worker: 'b', Runtime: 'c' } as Record<string, string>)[component!]!.repeat(40)
      expect(imageValue(uri)).toBe(
        `account.dkr.ecr.us-east-1.amazonaws.com/milo/${component!.toLowerCase()}:${commit}`
      )
    }
    // Only the two control steps run images; each one's command is its executable.
    expect(
      resources('AWS::Lambda::Function')
        .filter(([, fn]) => fn.Properties.PackageType === 'Image')
        .map(([id]) => id)
        .sort()
    ).toEqual(['ConductorStepFunction', 'DispatcherFunction'])
    for (const [id, command] of [
      ['DispatcherFunction', '/opt/milo/bin/dispatcher'],
      ['ConductorStepFunction', '/opt/milo/bin/conductor-step'],
    ] as const) {
      expect(body.Resources[id]!.Properties.Architectures).toEqual(['arm64'])
      expect(body.Resources[id]!.Properties.ImageConfig).toEqual({
        Command: [command],
        WorkingDirectory: '/var/task',
      })
    }
  })

  it('changes every Lambda configuration before publishing retained versions, including with reused images', () => {
    for (const [name, component] of [
      ['Api', 'Api'],
      ['Dispatcher', 'Worker'],
      ['ConductorStep', 'Worker'],
    ] as const) {
      expect(body.Resources[`${name}Alias`]!.Properties).toEqual({
        Name: 'live',
        FunctionName: { Ref: `${name}Function` },
        FunctionVersion: { 'Fn::GetAtt': [`${name}Version`, 'Version'] },
      })
      const version = body.Resources[`${name}Version`]!
      expect(version.DeletionPolicy).toBe('Retain')
      expect(serialized(version.Properties.Description)).toContain(`${component}SourceCommit`)
      expect(serialized(version.Properties.Description)).toContain('ConfigurationSourceCommit')
      // A parameter-only change publishes a new version too.
      expect(serialized(version.Properties.Description)).toContain('DeploymentDigest')
      // The function's configuration carries the description, so Lambda accepts the new version it names.
      const variables = (
        body.Resources[`${name}Function`]!.Properties.Environment as { Variables: Record<string, unknown> }
      ).Variables
      expect(variables.MILO_VERSION).toEqual(version.Properties.Description)
      expect(
        (body.Resources[`${name}Function`]!.Properties.Environment as { Variables: Record<string, unknown> })
          .Variables.MILO_CONFIGURATION_REVISION
      ).toEqual({ Ref: 'ConfigurationSourceCommit' })
    }
  })

  it('logs every released function as JSON lines filtered at INFO into its own retained log group', () => {
    for (const name of ['Api', 'Dispatcher', 'ConductorStep']) {
      // The server's log lines carry the `level` Lambda filters by; the Embedded Metric Format lines carry
      // none and count as INFO, so INFO keeps the alarm metrics, and the system level keeps START and REPORT.
      expect(body.Resources[`${name}Function`]!.Properties.LoggingConfig, name).toEqual({
        LogGroup: { Ref: expect.stringMatching(new RegExp(`^${name}Logs`)) },
        LogFormat: 'JSON',
        ApplicationLogLevel: 'INFO',
        SystemLogLevel: 'INFO',
      })
    }
  })

  it('runs the API from the zip of its commit on the OS-only arm64 runtime and publishes only that digest', () => {
    for (const name of ['ApiSourceCommit', 'ApiCodeSha256'])
      expect(body.Parameters[name]!.Default, name).toBeUndefined()
    const digest = new RegExp(body.Parameters.ApiCodeSha256!.AllowedPattern as string)
    expect(digest.test(`${'A'.repeat(42)}w=`)).toBe(true)
    for (const invalid of ['', 'a'.repeat(64), `sha256:${'a'.repeat(64)}`, `${'A'.repeat(43)}`])
      expect(digest.test(invalid)).toBe(false)
    const api = body.Resources.ApiFunction!.Properties
    expect(api).toMatchObject({
      FunctionName: 'milo-management-api',
      PackageType: 'Zip',
      Runtime: 'provided.al2023',
      Handler: 'bootstrap',
      Architectures: ['arm64'],
    })
    expect(api.ImageConfig).toBeUndefined()
    // The builder's bucket, under the key of the API's own commit.
    const code = api.Code as { S3Bucket: unknown; S3Key: unknown }
    expect(serialized(code.S3Bucket)).toContain('BuildSources')
    expect(code.S3Key).toEqual({
      'Fn::Join': ['', ['lambda/api/', { Ref: 'ApiSourceCommit' }, '.zip']],
    })
    // Lambda refuses to publish a version whose code is not the zip the builder made, and live names that version.
    expect(body.Resources.ApiVersion!.Properties.CodeSha256).toEqual({ Ref: 'ApiCodeSha256' })
    expect(body.Resources.ApiAlias!.Properties.FunctionVersion).toEqual({
      'Fn::GetAtt': ['ApiVersion', 'Version'],
    })
    // The API identity, its own revision, and its own retained logs.
    expect(api.Role).toEqual({ 'Fn::GetAtt': [roleId('ApiRole'), 'Arn'] })
    expect(api).toMatchObject({ Timeout: 900, MemorySize: 1024, EphemeralStorage: { Size: 512 } })
    expect(api.VpcConfig).toBeUndefined()
    const variables = (api.Environment as { Variables: Record<string, unknown> }).Variables
    expect(variables.MILO_REVISION).toEqual({ Ref: 'ApiSourceCommit' })
    const logGroup = resources('AWS::Logs::LogGroup').find(([logId]) => logId.startsWith('ApiLogs'))![1]
    expect(logGroup.Properties).toMatchObject({
      LogGroupName: '/aws/lambda/milo-management-api',
      RetentionInDays: 30,
    })
    expect(logGroup.DeletionPolicy).toBe('RetainExceptOnCreate')
    expect(api.LoggingConfig).toMatchObject({ LogGroup: { Ref: expect.stringMatching(/^ApiLogs/) } })
    // It waits for the grants it runs with and for the announcement it makes.
    const waits = body.Resources.ApiFunction!.DependsOn ?? []
    for (const grant of ['WorkerCodeDiscovery', 'ApiChangeAnnouncement'])
      expect([grant, waits.some((dependency) => dependency.startsWith(grant))]).toEqual([grant, true])
  })

  it('keeps repositories for the two images alone', () => {
    // The API is a zip, so no repository and no export is for it.
    expect(resources('AWS::ECR::Repository').map(([id]) => id.replace(/[0-9A-F]{8}$/, ''))).toEqual([
      'WorkerRepository',
      'RuntimeRepository',
    ])
    expect(serialized(foundationOutputs)).not.toContain('ApiRepository')
  })

  it('runs the dispatcher pass and the conductor step from the control image under their names, referenced by everything that invokes them', () => {
    for (const [id, name] of [
      ['Dispatcher', 'milo-dispatcher'],
      ['ConductorStep', 'milo-conductor-step'],
    ] as const) {
      const fn = body.Resources[`${id}Function`]!.Properties
      // The package type stays Image, so the functions keep their names and are updated in place.
      expect(fn).toMatchObject({ FunctionName: name, PackageType: 'Image', Architectures: ['arm64'] })
      expect(fn.Runtime).toBeUndefined()
      expect(fn.Role).toEqual({ 'Fn::GetAtt': [roleId('WorkerRole'), 'Arn'] })
      const logs = resources('AWS::Logs::LogGroup').find(([logId]) => logId.startsWith(`${id}Logs`))![1]
      expect(logs.Properties.LogGroupName).toBe(`/aws/lambda/${name}`)
      // Each waits for the Platform's grants it runs with (the canonical and telemetry ones are Foundation's, which
      // Platform waits for whole): the Code Runtime's record, the conductor machine and, for the dispatcher, its
      // announcement.
      const waits = body.Resources[`${id}Function`]!.DependsOn ?? []
      for (const grant of [
        'WorkerCodeDiscovery',
        'ConductorAccess',
        ...(id === 'Dispatcher' ? ['ControlStepAnnouncement'] : []),
      ])
        expect([grant, waits.some((dependency) => dependency.startsWith(grant))]).toEqual([grant, true])
    }
    expect(body.Resources.DispatcherFunction!.Properties).toMatchObject({
      ReservedConcurrentExecutions: 1,
      Timeout: 300,
      MemorySize: 1024,
      EphemeralStorage: { Size: 4096 },
    })
    expect(body.Resources.ConductorStepFunction!.Properties).toMatchObject({
      Timeout: 900,
      MemorySize: 2048,
      EphemeralStorage: { Size: 4096 },
    })
    // The state machine, the schedule, the rules, their roles, the alarms and the outputs reference the aliases
    // and functions; only the function, its logs and the image pull policy name it.
    const named = /milo-(?:dispatcher|conductor-step)(?![\w-])/
    for (const [resourceId, resource] of Object.entries(body.Resources).filter(
      ([resourceId]) =>
        !/^(?:Dispatcher|ConductorStep)(?:Function|Logs|LogAccess)|^WorkerRepository/.test(resourceId)
    ))
      expect([resourceId, named.test(serialized(resource.Properties))]).toEqual([resourceId, false])
    expect(serialized(body.Resources.ConductorMachine!.Properties.DefinitionString)).toContain(
      '{"Fn::GetAtt":["ConductorStepAlias","AliasArn"]}'
    )
    expect((body.Resources.DispatchSchedule!.Properties.Target as { Arn: unknown }).Arn).toEqual({
      'Fn::GetAtt': ['DispatcherAlias', 'AliasArn'],
    })
    // Lambda pulls the control image for these two functions alone.
    const [, worker] = resources('AWS::ECR::Repository').find(([id]) => id.startsWith('WorkerRepository'))!
    const pull = serialized(worker.Properties.RepositoryPolicyText)
    for (const name of ['function:milo-dispatcher', 'function:milo-conductor-step'])
      expect(pull).toContain(name)
    expect(pull).not.toMatch(/function:milo-(?:management-)?api\b/)
  })

  it('uses eight-hour Runtime capacity with idle 60s and lets the default endpoint follow each version', () => {
    const runtime = body.Resources.CodeRuntime!
    expect(runtime.Properties.LifecycleConfiguration).toEqual({
      IdleRuntimeSessionTimeout: 60,
      MaxLifetime: 28800,
    })
    expect(runtime.Properties.ProtocolConfiguration).toBe('HTTP')
    expect(runtime.DeletionPolicy).toBe('RetainExceptOnCreate')
    expect(runtime.UpdateReplacePolicy).toBe('Retain')
    expect(body.Resources.CodeRuntimeEndpoint).toBeUndefined()
    // Every caller checks the exact expected revision, so nothing waits for an endpoint to switch.
    for (const name of ['ApiFunction', 'DispatcherFunction', 'ConductorStepFunction'])
      expect(JSON.stringify(body.Resources[name]!.DependsOn ?? [])).not.toContain('Endpoint')
  })

  it('updates the control steps side by side with the Code Runtime, which they find through its record', () => {
    // Everything CloudFormation must finish before updating a resource: its references and DependsOn.
    const waitsFor = (start: string) => {
      const seen = new Set<string>()
      const visit = (id: string) => {
        const resource = body.Resources[id]
        if (!resource) return
        const text = JSON.stringify(resource.Properties ?? {})
        const refs = [
          ...[...text.matchAll(/"Ref":"([A-Za-z0-9]+)"/g)].map((match) => match[1]!),
          ...[...text.matchAll(/"Fn::GetAtt":\["([A-Za-z0-9]+)"/g)].map((match) => match[1]!),
          ...(resource.DependsOn ?? []),
        ]
        for (const ref of refs)
          if (body.Resources[ref] && !seen.has(ref)) {
            seen.add(ref)
            visit(ref)
          }
      }
      visit(start)
      return seen
    }
    // Neither waits for the other: the control steps' update does not wait for the Code Runtime's, nor the reverse.
    for (const step of [
      'DispatcherFunction',
      'ConductorStepFunction',
      'ConductorMachine',
      'DispatchSchedule',
    ]) {
      expect(body.Resources[step], step).toBeDefined()
      expect(waitsFor(step).has('CodeRuntime'), step).toBe(false)
      expect(waitsFor('CodeRuntime').has(step), step).toBe(false)
    }
    // The record holds the exact Code Runtime ARN, and the API and control steps may read that record only.
    expect(body.Resources.CodeRuntimeRecord!.Properties).toMatchObject({
      Name: '/milo/runtime/code-arn',
      Type: 'String',
      Value: { 'Fn::GetAtt': ['CodeRuntime', 'AgentRuntimeArn'] },
    })
    const discoveryId = Object.keys(body.Resources).find((id) => id.startsWith('WorkerCodeDiscovery'))!
    const discovery = body.Resources[discoveryId]!.Properties as {
      PolicyDocument: { Statement: { Action: unknown; Resource: unknown }[] }
      Roles: unknown[]
    }
    expect(discovery.PolicyDocument.Statement).toHaveLength(1)
    expect(discovery.PolicyDocument.Statement[0]!.Action).toBe('ssm:GetParameter')
    expect(serialized(discovery.PolicyDocument.Statement[0]!.Resource)).toContain(
      ':parameter/milo/runtime/code-arn'
    )
    expect(serialized(discovery.PolicyDocument.Statement[0]!.Resource)).not.toContain('*')
    expect(discovery.Roles).toHaveLength(2)
    for (const step of ['ApiFunction', 'DispatcherFunction', 'ConductorStepFunction'])
      expect(body.Resources[step]!.DependsOn).toContain(discoveryId)
    // No Lambda waits for the Code Runtime, so the runtime's multi-minute update runs beside theirs.
    const waitsForRuntime = (id: string, seen = new Set<string>()): boolean => {
      if (seen.has(id)) return false
      seen.add(id)
      const resource = body.Resources[id]
      if (!resource) return false
      const refs = new Set(
        [
          ...(resource.DependsOn ?? []),
          ...serialized(resource.Properties).matchAll(/"(?:Ref|Fn::GetAtt)":\[?"([A-Za-z0-9]+)"/g),
        ].map((m) => (typeof m === 'string' ? m : m[1]!))
      )
      return [...refs].some((ref) => ref === 'CodeRuntime' || waitsForRuntime(ref, seen))
    }
    for (const fn of ['ApiFunction', 'DispatcherFunction', 'ConductorStepFunction'])
      expect([fn, waitsForRuntime(fn)]).toEqual([fn, false])
    // Invocation stays scoped to the exact Code Runtime and its default endpoint, for the API and the worker.
    const invocations = resources('AWS::IAM::Policy').filter(([, policy]) =>
      actions((policy.Properties.PolicyDocument as Document).Statement).includes(
        'bedrock-agentcore:InvokeAgentRuntime'
      )
    )
    expect(invocations).toHaveLength(1)
    const [invocationId, invocation] = invocations[0]!
    expect(invocation.Properties.Roles).toEqual([{ Ref: roleId('ApiRole') }, { Ref: roleId('WorkerRole') }])
    const invoked = (invocation.Properties.PolicyDocument as Document).Statement[0]!.Resource
    expect(serialized(invoked)).toContain('CodeRuntime')
    expect(serialized(invoked)).not.toContain('*')
    // No function waits for the record or the invocation permission: one that cannot read the record or call
    // the runtime yet is not ready.
    for (const step of ['ApiFunction', 'DispatcherFunction', 'ConductorStepFunction'])
      for (const dependency of ['CodeRuntimeRecord', invocationId])
        expect(body.Resources[step]!.DependsOn).not.toContain(dependency)
  })

  it('passes canonical settings only to the control plane and the model secret only to Code Runtime', () => {
    const api = (body.Resources.ApiFunction!.Properties.Environment as { Variables: Record<string, unknown> })
      .Variables
    const worker = controlEnvironment('ConductorStepFunction')
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    expect(controlEnvironment('DispatcherFunction')).toEqual(worker)
    for (const env of [api, worker]) {
      expect(env).toMatchObject({
        MILO_ENVIRONMENT: 'production',
        MILO_AWS_REGION: 'us-east-1',
        MILO_DATA_SECRET_ARN: { Ref: 'DataSecret' },
        MILO_RUNTIME_QUALIFIER: 'DEFAULT',
        MILO_RUNTIME_REVISION: { Ref: 'RuntimeSourceCommit' },
      })
      for (const key of ['MILO_TABLE', 'MILO_ARTIFACT_BUCKET', 'MILO_COGNITO_ISSUER', 'MILO_COGNITO_DOMAIN'])
        expect(env[key]).toBeDefined()
      expect(env.MILO_MODEL_SECRET_ARN).toBeUndefined()
      expect(env.MILO_QUEUE_URL).toBeUndefined()
    }
    // The control steps, which the distribution does not front, have the installation's address and client themselves.
    expect(serialized(worker.MILO_PUBLIC_URL)).toContain('DomainName')
    expect(worker.MILO_COGNITO_CLIENT_ID).toEqual({ Ref: expect.stringMatching(/^UserPoolBrowser/) })
    // The API and the control steps read the deployment's record of the Code Runtime.
    expect(api.MILO_RUNTIME_ARN).toBeUndefined()
    expect(api.MILO_RUNTIME_ARN_PARAMETER).toBe('/milo/runtime/code-arn')
    expect(worker.MILO_RUNTIME_ARN).toBeUndefined()
    expect(worker.MILO_RUNTIME_ARN_PARAMETER).toBe('/milo/runtime/code-arn')
    expect(Object.keys(api).filter((key) => key.startsWith('MILO_WORKER'))).toEqual([])
    expect(runtime.MILO_MODEL_SECRET_ARN).toBeUndefined()
    expect(runtime.MILO_MODEL_PROVIDER).toBe('bedrock-runtime')
    // The model is the installation's synthesized choice, the same one its IAM scope names.
    expect(runtime.MILO_MODEL).toBe('global.openai.gpt-6.1-sol')
    // No other component names a model.
    expect(Object.keys(worker).filter((key) => key.includes('MODEL'))).toEqual([])
    expect(Object.keys(api).filter((key) => key.includes('MODEL'))).toEqual([])
    expect(runtime.AWS_REGION).toBe('us-east-1')
    expect(worker.AWS_REGION).toBeUndefined()
    expect(api.AWS_REGION).toBeUndefined()
    const artifactBucket = resources('AWS::S3::Bucket').find(([id]) => id.startsWith('Artifacts'))![0]
    expect(runtime.MILO_JOB_S3_ORIGIN).toEqual({
      'Fn::Join': ['', ['https://', { 'Fn::GetAtt': [artifactBucket, 'RegionalDomainName'] }]],
    })
    expect(body.Parameters.Model).toBeUndefined()
    expect(Object.keys(runtime).sort()).toEqual(
      [
        'DISABLE_ADOT_OBSERVABILITY',
        'AWS_REGION',
        'MILO_AWS_REGION',
        'MILO_ENVIRONMENT',
        'MILO_MODEL_PROVIDER',
        'MILO_MODEL',
        'MILO_JOB_S3_ORIGIN',
        'MILO_REVISION',
        'MILO_WORKSPACE_CACHE',
      ].sort()
    )
  })

  it('runs one scheduled dispatcher pass at a time, serves notifications through the conductor step, and each run by its own conductor', () => {
    expect(body.Resources.DispatcherFunction!.Properties).toMatchObject({
      Timeout: 300,
      ReservedConcurrentExecutions: 1,
    })
    expect(body.Resources.ConductorStepFunction!.Properties).toMatchObject({ Timeout: 900 })
    expect(body.Resources.ConductorStepFunction!.Properties.ReservedConcurrentExecutions).toBeUndefined()
    expect(body.Resources.DispatchSchedule!.Properties).toMatchObject({
      ScheduleExpression: 'rate(1 minute)',
      FlexibleTimeWindow: { Mode: 'OFF' },
      Target: { RetryPolicy: { MaximumRetryAttempts: 0 } },
    })
    expect(serialized(body.Resources.DispatchSchedule!.Properties.Target)).toContain('DispatcherAlias')
    // Each scheduled pass is told the instant it was scheduled for, so it hands over before the next one.
    const target = body.Resources.DispatchSchedule!.Properties.Target as { Input: string }
    expect(JSON.parse(target.Input)).toEqual({
      scheduledAt: '<aws.scheduler.scheduled-time>',
    })
    // Only this installation's announcements: another one in the account and Region names its own namespace.
    expect(body.Resources.DispatchOnChange!.Properties.EventPattern).toEqual({
      source: ['milo.control'],
      'detail-type': ['Milo state changed'],
      detail: { namespace: ['milo'] },
    })
    // A change announcement runs its tick through the conductor step, which the dispatcher's one pass at a time
    // never holds back.
    expect(body.Resources.DispatchOnChange!.Properties.Targets).toEqual([
      {
        Id: 'Dispatch',
        Arn: { 'Fn::GetAtt': ['ConductorStepAlias', 'AliasArn'] },
        RetryPolicy: { MaximumRetryAttempts: 2, MaximumEventAgeInSeconds: 60 },
      },
    ])
    // Nothing polls a queue; only the schedule starts the dispatcher, and only the two notification rules the
    // conductor step.
    template.resourceCountIs('AWS::Lambda::EventSourceMapping', 0)
    template.resourceCountIs('AWS::Events::Rule', 2)
    template.resourceCountIs('AWS::Scheduler::Schedule', 1)
    const permissions = resources('AWS::Lambda::Permission').filter(
      ([, r]) => r.Properties.Principal === 'events.amazonaws.com'
    )
    const sources = (alias: string) =>
      permissions
        .filter(
          ([, r]) =>
            serialized(r.Properties.FunctionName) === serialized({ 'Fn::GetAtt': [alias, 'AliasArn'] })
        )
        .map(([, r]) => r.Properties.SourceArn)
        .sort((a, b) => serialized(a).localeCompare(serialized(b)))
    expect(sources('DispatcherAlias')).toEqual([])
    expect(sources('ConductorStepAlias')).toEqual([
      { 'Fn::GetAtt': ['DispatchOnChange', 'Arn'] },
      { 'Fn::GetAtt': ['DispatchOnConductorEnd', 'Arn'] },
    ])
    expect(permissions).toHaveLength(2)
    for (const [, permission] of permissions)
      expect(permission.Properties).toMatchObject({
        Action: 'lambda:InvokeFunction',
        SourceAccount: { Ref: 'AWS::AccountId' },
      })
  })

  it('records any conductor execution end and runs a pass of one tick with it through the conductor step', () => {
    // A run whose conductor ended between ticks has only the dispatcher to judge its stop, so the end of a
    // conductor execution is recorded and judged at once instead of at the next tick.
    const rule = body.Resources.DispatchOnConductorEnd!.Properties
    const pattern = rule.EventPattern as {
      source: string[]
      'detail-type': string[]
      detail: { status: string[]; stateMachineArn: unknown[] }
    }
    expect(pattern.source).toEqual(['aws.states'])
    expect(pattern['detail-type']).toEqual(['Step Functions Execution Status Change'])
    expect([...pattern.detail.status].sort()).toEqual(['ABORTED', 'FAILED', 'SUCCEEDED', 'TIMED_OUT'])
    expect(pattern.detail.stateMachineArn).toHaveLength(1)
    // Only the conductor machine's own executions: its ARN names the machine the conductor step starts.
    expect(serialized(pattern.detail.stateMachineArn[0])).toContain(':stateMachine:milo-conductor')
    expect(Object.keys(pattern).sort()).toEqual(['detail', 'detail-type', 'source'])
    const targets = rule.Targets as { Arn: unknown; RetryPolicy: unknown }[]
    // The conductor step records the end and runs a pass of one tick with it at once.
    expect(targets).toHaveLength(1)
    expect(targets[0]!.Arn).toEqual({ 'Fn::GetAtt': ['ConductorStepAlias', 'AliasArn'] })
    expect(targets[0]!.RetryPolicy).toEqual({ MaximumRetryAttempts: 2, MaximumEventAgeInSeconds: 60 })
    // The scheduled pass stays the fallback when this notification is lost.
    expect(body.Resources.DispatchSchedule!.Properties.ScheduleExpression).toBe('rate(1 minute)')
  })

  it('advances a run by steps with a short wait or a wait until a due retry, and never waits on compute', () => {
    const machine = body.Resources.ConductorMachine!.Properties
    expect(machine.StateMachineType).toBe('STANDARD')
    const text = serialized(machine.DefinitionString)
    for (const fragment of [
      '\\"StartAt\\":\\"Step\\"',
      '\\"Resource\\":\\"arn:aws:states:::lambda:invoke\\"',
      '\\"OutputPath\\":\\"$.Payload\\"',
      '\\"Payload\\":{\\"runId.$\\":\\"$.runId\\",\\"conductor.$\\":\\"$.conductor\\",\\"loop.$\\":\\"$.loop\\"}',
      '\\"Seconds\\":10',
      '\\"TimestampPath\\":\\"$.until\\"',
      '\\"StringEquals\\":\\"continue\\"',
      '\\"StringEquals\\":\\"wait\\"',
      '\\"Type\\":\\"Succeed\\"',
    ])
      expect(text).toContain(fragment)
    expect(text).toContain('ConductorStepAlias')
    // Waiting happens in the state machine, not in a function or a session.
    expect(text).not.toContain('waitForTaskToken')
  })
})

describe('AWS-managed networking', () => {
  it('can synthesize Foundation in another region before images or compute exist', () => {
    const app = testApp('foundation')
    const config = {
      namespace: 'milo',
      region: 'eu-west-1',
      model: 'global.openai.gpt-6.1-sol',
    }
    const foundation = new FoundationStack(app, 'FoundationOnly', { config, env: { region: config.region } })
    const standalone = Template.fromStack(foundation)
    standalone.resourceCountIs('AWS::BedrockAgentCore::Runtime', 0)
    expect(
      Object.values(standalone.findResources('AWS::ECR::Repository'))
        .map((repository) => repository.Properties.RepositoryName as string)
        .sort()
    ).toEqual(['milo/runtime', 'milo/worker'])
    expect(
      Object.values(standalone.toJSON().Resources as Record<string, Resource>).filter((resource) =>
        resource.Type.startsWith('AWS::EC2::')
      )
    ).toEqual([])
    expect(foundation.dependencies).toEqual([])
    expect(app.synth().manifest.missing ?? []).toEqual([])
  })

  it('uses PUBLIC Runtime networking and unattached Lambdas without account lookups', () => {
    expect(missing ?? []).toEqual([])
    expect(body.Resources.CodeRuntime!.Properties.NetworkConfiguration).toEqual({ NetworkMode: 'PUBLIC' })
    for (const [, fn] of resources('AWS::Lambda::Function')) {
      expect(fn.Properties.VpcConfig).toBeUndefined()
    }
  })

  it('creates no VPC infrastructure or EC2 grants for workload identities', () => {
    expect(
      Object.values(body.Resources).filter((resource) => resource.Type.startsWith('AWS::EC2::'))
    ).toEqual([])
    for (const role of [
      'ApiRole',
      'WorkerRole',
      'CodeRuntimeRole',
      'ConductorMachineRole',
      'DispatchScheduleRole',
    ]) {
      expect(actions(statementsFor(role)).filter((action) => action.startsWith('ec2:'))).toEqual([])
    }
  })
})

describe('single product origin and user identity', () => {
  it('serves every /api path from the API alias through a streaming, IAM-only Function URL', () => {
    template.resourceCountIs('AWS::ApiGateway::RestApi', 0)
    template.resourceCountIs('AWS::ApiGatewayV2::Api', 0)
    expect(Object.values(body.Resources).some((resource) => /^AWS::ApiGateway/.test(resource.Type))).toBe(
      false
    )
    const urls = resources('AWS::Lambda::Url')
    expect(urls).toHaveLength(1)
    const [id, url] = urls[0]!
    expect(url.Properties).toEqual({
      AuthType: 'AWS_IAM',
      InvokeMode: 'RESPONSE_STREAM',
      Qualifier: 'live',
      TargetFunctionArn: { Ref: 'ApiFunction' },
    })
    expect(url.DependsOn).toContain('ApiAlias')
    expect(body.Resources.ApiFunction!.Properties.Timeout).toBe(900)
    const distribution = resources('AWS::CloudFront::Distribution')[0]![1].Properties.DistributionConfig as {
      Origins: Record<string, unknown>[]
      CacheBehaviors: Record<string, unknown>[]
    }
    const api = distribution.Origins.find((origin) => origin.CustomOriginConfig)!
    expect(api.DomainName).toEqual({
      'Fn::Select': [2, { 'Fn::Split': ['/', { 'Fn::GetAtt': [id, 'FunctionUrl'] }] }],
    })
    expect(api.OriginPath).toBeUndefined()
    expect(api.CustomOriginConfig).toEqual({
      OriginProtocolPolicy: 'https-only',
      OriginReadTimeout: 120,
      OriginSSLProtocols: ['TLSv1.2'],
    })
    expect(distribution.CacheBehaviors.map((behavior) => behavior.PathPattern)).toEqual(['/api', '/api/*'])
    for (const behavior of distribution.CacheBehaviors) {
      expect(behavior.TargetOriginId).toBe(api.Id)
      expect(behavior.ViewerProtocolPolicy).toBe('https-only')
      expect(behavior.CachePolicyId).toBe('4135ea2d-6df8-44a3-9df3-4b5a84be39ad')
      expect(behavior.LambdaFunctionAssociations).toBeUndefined()
    }
  })

  it('signs API origin requests through a Lambda OAC and lets only this distribution invoke the live alias', () => {
    const distribution = resources('AWS::CloudFront::Distribution')[0]!
    const config = distribution[1].Properties.DistributionConfig as { Origins: Record<string, unknown>[] }
    const api = config.Origins.find((origin) => origin.CustomOriginConfig)!
    const accessId = (api.OriginAccessControlId as { 'Fn::GetAtt': string[] })['Fn::GetAtt'][0]!
    expect(body.Resources[accessId]!.Properties.OriginAccessControlConfig).toEqual({
      Name: 'milo-us-east-1-api',
      OriginAccessControlOriginType: 'lambda',
      SigningBehavior: 'always',
      SigningProtocol: 'sigv4',
    })
    const permissions = resources('AWS::Lambda::Permission').filter(
      ([, r]) => r.Properties.Principal === 'cloudfront.amazonaws.com'
    )
    const source = {
      'Fn::Join': [
        '',
        [
          'arn:',
          { Ref: 'AWS::Partition' },
          ':cloudfront::',
          { Ref: 'AWS::AccountId' },
          ':distribution/',
          { Ref: distribution[0] },
        ],
      ],
    }
    // A Function URL call needs both actions; the second only through the URL. Both name the alias and the one
    // distribution, never the function's other versions or any other caller.
    expect(
      permissions.map(([, r]) => r.Properties).sort((a, b) => serialized(a).localeCompare(serialized(b)))
    ).toEqual([
      {
        Action: 'lambda:InvokeFunction',
        FunctionName: { 'Fn::GetAtt': ['ApiAlias', 'AliasArn'] },
        InvokedViaFunctionUrl: true,
        Principal: 'cloudfront.amazonaws.com',
        SourceArn: source,
      },
      {
        Action: 'lambda:InvokeFunctionUrl',
        FunctionName: { 'Fn::GetAtt': ['ApiAlias', 'AliasArn'] },
        FunctionUrlAuthType: 'AWS_IAM',
        Principal: 'cloudfront.amazonaws.com',
        SourceArn: source,
      },
    ])
    expect(
      resources('AWS::Lambda::Permission').filter(([, r]) =>
        serialized(r.Properties.FunctionName).includes('Api')
      )
    ).toHaveLength(2)
    template.hasResourceProperties('AWS::CloudFront::OriginRequestPolicy', {
      OriginRequestPolicyConfig: Match.objectLike({
        CookiesConfig: { CookieBehavior: 'all' },
        QueryStringsConfig: { QueryStringBehavior: 'all' },
        HeadersConfig: { HeaderBehavior: 'allExcept', Headers: ['Host'] },
      }),
    })
  })

  it('attaches the us-east-1 CloudFront web ACL with blocking managed rules to the distribution', () => {
    const distribution = resources('AWS::CloudFront::Distribution')[0]![1]
    expect((distribution.Properties.DistributionConfig as { WebACLId: unknown }).WebACLId).toEqual({
      Ref: 'EdgeWebAclArn',
    })
    expect(body.Parameters.EdgeWebAclArn!.AllowedPattern).toContain(':wafv2:us-east-1:')
    expect(body.Parameters.EdgeWebAclArn!.AllowedPattern).toContain(':global/webacl/')
    template.resourceCountIs('AWS::WAFv2::WebACL', 0)
    template.resourceCountIs('AWS::WAFv2::WebACLAssociation', 0)
    const edge = edgeTemplate.toJSON() as Synthesized
    expect(Object.values(edge.Resources).map((resource) => resource.Type)).toEqual(['AWS::WAFv2::WebACL'])
    edgeTemplate.hasResourceProperties('AWS::WAFv2::WebACL', {
      Name: 'milo-cloudfront',
      Scope: 'CLOUDFRONT',
      DefaultAction: { Allow: {} },
      Rules: [
        Match.objectLike({
          Name: 'AWSManagedRulesCommonRuleSet',
          OverrideAction: { None: {} },
          Statement: {
            ManagedRuleGroupStatement: Match.objectLike({
              VendorName: 'AWS',
              RuleActionOverrides: Match.arrayWith([
                { Name: 'SizeRestrictions_BODY', ActionToUse: { Count: {} } },
              ]),
            }),
          },
        }),
        Match.objectLike({ Name: 'AWSManagedRulesKnownBadInputsRuleSet', OverrideAction: { None: {} } }),
      ],
    })
    expect(Object.keys(edge.Outputs ?? {})).toEqual(['WebAclArn'])
  })

  it('serves static files from the private web bucket through its S3 OAC', () => {
    template.hasResourceProperties('AWS::CloudFront::OriginAccessControl', {
      OriginAccessControlConfig: {
        Name: 'milo-us-east-1-web',
        OriginAccessControlOriginType: 's3',
        SigningBehavior: 'always',
        SigningProtocol: 'sigv4',
      },
    })
    const distribution = resources('AWS::CloudFront::Distribution')[0]![1].Properties.DistributionConfig as {
      Origins: Record<string, unknown>[]
      DefaultCacheBehavior: Record<string, unknown>
    }
    const web = distribution.Origins.find((origin) => origin.S3OriginConfig)!
    expect(web.OriginAccessControlId).toBeDefined()
    expect(distribution.DefaultCacheBehavior.TargetOriginId).toBe(web.Id)
    expect(serialized(distribution.DefaultCacheBehavior.FunctionAssociations)).toContain('StaticRouteRewrite')
    const webPolicy = resources('AWS::S3::BucketPolicy').find(([, r]) =>
      serialized(r.Properties.PolicyDocument).includes('cloudfront.amazonaws.com')
    )![1].Properties.PolicyDocument as Document
    const allow = webPolicy.Statement.find((s) => s.Effect === 'Allow')!
    expect(allow.Action).toBe('s3:GetObject')
    expect(serialized(allow.Condition)).toContain('AWS:SourceArn')
    expect(serialized(allow.Condition)).toContain('distribution/')
  })

  it("records the installation's address and sign-in client for the API, which only it may read", () => {
    const records = Object.fromEntries(
      resources('AWS::SSM::Parameter')
        .filter(([, r]) => String(r.Properties.Name).startsWith('/milo/console/'))
        .map(([, r]) => [r.Properties.Name, r.Properties.Value])
    )
    expect(records).toEqual({
      '/milo/console/public-url': {
        'Fn::Join': [
          '',
          ['https://', { 'Fn::GetAtt': [resources('AWS::CloudFront::Distribution')[0]![0], 'DomainName'] }],
        ],
      },
      '/milo/console/client-id': { Ref: expect.stringMatching(/^UserPoolBrowser/) },
    })
    const readers = resources('AWS::IAM::Policy').filter(([, policy]) =>
      serialized(policy.Properties.PolicyDocument).includes('parameter/milo/console/')
    )
    expect(readers).toHaveLength(1)
    const [readerId, reader] = readers[0]!
    expect(serialized(reader.Properties.Roles)).toContain(roleId('ApiRole'))
    expect((reader.Properties.Roles as unknown[]).length).toBe(1)
    expect((reader.Properties.PolicyDocument as Document).Statement).toEqual([
      expect.objectContaining({ Action: 'ssm:GetParameter' }),
    ])
    // The function waits for its permission to read them, not for the records, so no cycle forms.
    expect(body.Resources.ApiFunction!.DependsOn).toContain(readerId)
  })

  it('creates a public code-flow client with exact CloudFront callback and no Cognito group authority', () => {
    template.hasResourceProperties('AWS::Cognito::UserPoolClient', {
      GenerateSecret: false,
      AllowedOAuthFlows: ['code'],
      AllowedOAuthFlowsUserPoolClient: true,
      ExplicitAuthFlows: ['ALLOW_REFRESH_TOKEN_AUTH'],
    })
    const client = resources('AWS::Cognito::UserPoolClient')[0]![1].Properties
    expect(client.CallbackURLs).toHaveLength(1)
    expect(serialized(client.CallbackURLs)).toContain('/api/auth/callback')
    expect(serialized(client.CallbackURLs)).toContain('DomainName')
    expect(serialized(client.CallbackURLs)).not.toMatch(/localhost|http:/)
    template.resourceCountIs('AWS::Cognito::UserPoolGroup', 0)
    template.hasResourceProperties('AWS::Cognito::UserPoolDomain', { ManagedLoginVersion: 2 })
    // An installation that names no prefix gets one from its namespace, account and Region.
    expect(body.Parameters.CognitoDomainPrefix!.Default).toBe('')
    const [, domain] = resources('AWS::Cognito::UserPoolDomain')[0]!
    expect(domain.Properties.Domain).toEqual({
      'Fn::If': [
        'CognitoDomainPrefixChosen',
        { Ref: 'CognitoDomainPrefix' },
        { 'Fn::Join': ['-', ['milo', { Ref: 'AWS::AccountId' }, 'us-east-1']] },
      ],
    })
  })

  it('contains no ECS/EKS schedulers or context-resolved account IDs', () => {
    expect(
      Object.values(body.Resources).some((resource) =>
        /^AWS::(ECS|EKS|ElasticLoadBalancingV2)::/.test(resource.Type)
      )
    ).toBe(false)
    expect(serialized(body)).not.toMatch(/\b\d{12}\b/)
    expect(serialized(body)).toContain('AWS::AccountId')
    expect(missing ?? []).toEqual([])
  })
})

describe('observability through CloudWatch Omni', () => {
  it('deletes every version of a job object, which carries unredacted model calls, within seven days and keeps canonical blobs', () => {
    const [, artifacts] = resources('AWS::S3::Bucket').find(([id]) => id.startsWith('Artifacts'))!
    const rules = (artifacts.Properties.LifecycleConfiguration as { Rules: Record<string, unknown>[] }).Rules
    expect(rules).toEqual([
      {
        Id: 'JobObjects',
        Prefix: 'jobs/',
        Status: 'Enabled',
        ExpirationInDays: 4,
        NoncurrentVersionExpiration: { NoncurrentDays: 1 },
        AbortIncompleteMultipartUpload: { DaysAfterInitiation: 1 },
      },
      { Id: 'JobDeleteMarkers', Prefix: 'jobs/', Status: 'Enabled', ExpiredObjectDeleteMarker: true },
    ])
    // Amazon S3 rounds each lifecycle time up to the next UTC midnight, and a noncurrent version's days start
    // when its successor, the delete marker the expiration creates asynchronously, is created. The latest
    // schedule from the rule's own values, for any creation time and a marker made within the day it is due,
    // still deletes every version within seven days.
    const DAY = 86_400_000
    const midnight = (at: number) => Math.ceil(at / DAY) * DAY
    const days = rules[0]!.ExpirationInDays as number
    const noncurrent = (rules[0]!.NoncurrentVersionExpiration as { NoncurrentDays: number }).NoncurrentDays
    const day = Date.UTC(2026, 10, 25)
    for (const created of [day + 1, day + 3 * 3_600_000, day + DAY / 2, day + DAY - 1])
      for (const markerDelay of [0, 1, DAY / 2, DAY - 1]) {
        const marker = midnight(created + days * DAY) + markerDelay
        const deleted = midnight(marker + noncurrent * DAY)
        expect([created, markerDelay, deleted - created]).toEqual([
          created,
          markerDelay,
          expect.toSatisfy((after: number) => after <= 7 * DAY),
        ])
      }
    // Release build inputs and proofs expire after a week and unused build cache copies after a month; the Lambda
    // zips, which a rollback deploys again, are kept. No other bucket expires anything.
    const [, builds] = resources('AWS::S3::Bucket').find(([id]) => id.startsWith('BuildSources'))!
    expect((builds.Properties.LifecycleConfiguration as { Rules: unknown[] }).Rules).toEqual([
      ...['releases/', 'proofs/'].map((prefix, index) => ({
        Id: ['BuildInputs', 'BuildProofs'][index],
        Prefix: prefix,
        Status: 'Enabled',
        ExpirationInDays: 7,
        NoncurrentVersionExpiration: { NoncurrentDays: 1 },
      })),
      {
        Id: 'BuildCache',
        Prefix: 'cache/',
        Status: 'Enabled',
        ExpirationInDays: 30,
        NoncurrentVersionExpiration: { NoncurrentDays: 1 },
      },
      {
        Id: 'LambdaPackages',
        Prefix: 'lambda/',
        Status: 'Enabled',
        NoncurrentVersionExpiration: { NoncurrentDays: 1 },
      },
    ])
    for (const [id, bucket] of resources('AWS::S3::Bucket').filter(
      ([id]) => !id.startsWith('Artifacts') && !id.startsWith('BuildSources')
    ))
      expect([id, bucket.Properties.LifecycleConfiguration]).toEqual([id, undefined])
  })

  it('owns none of the Region-wide trace resources and ensures them through one step that cannot delete or rewrite them', () => {
    // Transaction Search, its spans log group and the Omni domain may already serve other systems.
    expect(resources('AWS::XRay::TransactionSearchConfig')).toEqual([])
    expect(resources('AWS::Logs::ResourcePolicy')).toEqual([])
    expect(
      resources('AWS::Logs::LogGroup').filter(([, group]) => group.Properties.LogGroupName === 'aws/spans')
    ).toEqual([])
    const ensured = resources('Custom::MiloSharedObservability')
    expect(ensured).toHaveLength(1)
    const [, step] = ensured[0]!
    // The space is an installation parameter: an existing one by name, by default the namespace.
    expect(step.Properties).toMatchObject({ spaceName: { Ref: 'ObservabilitySpace' } })
    expect(body.Parameters.ObservabilitySpace!.Default).toBe('milo')
    expect(serialized(step.Properties.domainName)).toContain('milo-')
    const ensureRole = roleId('SharedObservabilityFunctionServiceRole')
    const ensure = resources('AWS::IAM::Policy')
      .filter(([, policy]) => serialized(policy.Properties.Roles).includes(`"Ref":"${ensureRole}"`))
      .flatMap(([, policy]) => (policy.Properties.PolicyDocument as Document).Statement)
    expect(actions(ensure).filter((action) => /Delete|Remove|Untag|Disassociate/.test(action))).toEqual([])
    // It sets retention only on the groups of Transaction Search.
    for (const statement of ensure.filter((s) => actions([s]).includes('logs:PutRetentionPolicy')))
      expect(serialized(statement.Resource)).not.toMatch(/log-group:\*|"\*"/)
    expect(actions(ensure)).toEqual(
      expect.arrayContaining(['cloudwatch:CreateSpace', 'xray:UpdateTraceSegmentDestination', 'iam:PassRole'])
    )
    const pass = ensure.find((s) => actions([s]).includes('iam:PassRole'))!
    expect(serialized(pass.Resource)).toContain('OmniDataAccess')
    // Omni reads through a role only CloudWatch of this account may assume.
    const trust = serialized(body.Resources[roleId('OmniDataAccess')]!.Properties.AssumeRolePolicyDocument)
    for (const expected of ['cloudwatch.amazonaws.com', 'aws:SourceAccount'])
      expect(trust).toContain(expected)
  })

  it('sends the spans of the API, the dispatcher and the conductor step over OTLP only, with the permission it needs', () => {
    // Their spans are Milo's own OTLP spans; no Lambda writes invocation segments of its own.
    for (const name of ['Api', 'Dispatcher', 'ConductorStep'])
      expect(body.Resources[`${name}Function`]!.Properties.TracingConfig).toBeUndefined()
    for (const role of ['ApiRole', 'WorkerRole'])
      expect(actions(statementsFor(role))).toEqual(
        expect.arrayContaining(['xray:PutTraceSegments', 'xray:PutTelemetryRecords'])
      )
    // Each sends its telemetry as its own service in the installation namespace.
    for (const name of ['ApiFunction', 'DispatcherFunction', 'ConductorStepFunction'])
      expect(controlEnvironment(name).MILO_NAMESPACE).toBe('milo')
  })

  it('runs every function on ARM64 without a language runtime', () => {
    const functions = resources('AWS::Lambda::Function')
    expect(functions.length).toBeGreaterThan(6)
    for (const [id, { Properties }] of functions) {
      const runtime = Properties.PackageType === 'Image' ? undefined : 'provided.al2023'
      expect([id, Properties.Runtime, Properties.Architectures]).toEqual([id, runtime, ['arm64']])
    }
  })

  it('runs each deployment step from the one zip the builder made, in a function of its own', () => {
    const steps = {
      OperatorBootstrap: 'operator-bootstrap',
      InstallationAgentBootstrap: 'installation-agent',
      CodeRuntimeLogRetention: 'runtime-logs',
      SharedObservability: 'shared-observability',
    }
    const roles = new Set<string>()
    for (const [id, step] of Object.entries(steps)) {
      const resource = body.Resources[id]!
      const [functionId] = (resource.Properties.ServiceToken as { 'Fn::GetAtt': [string] })['Fn::GetAtt']
      const { Properties } = body.Resources[functionId]!
      expect(Properties).toMatchObject({
        Runtime: 'provided.al2023',
        Handler: 'bootstrap',
        Architectures: ['arm64'],
        Environment: { Variables: { MILO_DEPLOY_STEP: step } },
      })
      expect((Properties.Code as { S3Key: unknown }).S3Key).toEqual({
        'Fn::Join': ['', ['lambda/deploy-steps/', { Ref: 'DeployStepsSourceCommit' }, '.zip']],
      })
      roles.add(serialized(Properties.Role))
      // Lambda refuses the version when the code is not the builder's, before the step runs.
      const version = body.Resources[`${id}Version`]!
      expect(version.Properties).toEqual({
        CodeSha256: { Ref: 'DeployStepsCodeSha256' },
        FunctionName: { Ref: functionId },
      })
      expect(resource.DependsOn).toContain(`${id}Version`)
    }
    expect(roles.size).toBe(4)
  })

  it('lets a deployment step write to its own log group and never make it, which would outlive the stack', () => {
    for (const id of [
      'OperatorBootstrap',
      'InstallationAgentBootstrap',
      'CodeRuntimeLogRetention',
      'SharedObservability',
    ]) {
      const role = roleId(`${id}FunctionServiceRole`)
      const [group] = resources('AWS::Logs::LogGroup').find(([one]) => one.startsWith(`${id}Logs`))!
      expect([id, body.Resources[role]!.Properties.ManagedPolicyArns]).toEqual([id, undefined])
      const granted = resources('AWS::IAM::Policy')
        .filter(([, policy]) => serialized(policy.Properties.Roles).includes(`"Ref":"${role}"`))
        .flatMap(([, policy]) => (policy.Properties.PolicyDocument as Document).Statement)
      const writing = granted.filter((s) => actions([s]).includes('logs:PutLogEvents'))
      expect([id, writing.map((s) => [actions([s]), s.Resource])]).toEqual([
        id,
        [[['logs:CreateLogStream', 'logs:PutLogEvents'], { 'Fn::GetAtt': [group, 'Arn'] }]],
      ])
      for (const statement of granted.filter((s) => actions([s]).includes('logs:CreateLogGroup')))
        expect(serialized(statement.Resource)).not.toMatch(new RegExp(`${group}|log-group:\\*|^"\\*"$`))
    }
  })

  it("keeps the Code Runtime's own log groups for the installation's log retention, and no others", () => {
    const [[, step]] = resources('Custom::MiloCodeRuntimeLogRetention') as [[string, Resource]]
    const properties = step.Properties
    expect(properties.retentionInDays).toBe(30)
    // The same retention as the Lambdas' own logs and the deploy steps' logs.
    expect(resources('AWS::Logs::LogGroup').length).toBeGreaterThan(4)
    for (const [id, group] of resources('AWS::Logs::LogGroup'))
      expect([id, group.Properties.RetentionInDays]).toEqual([id, 30])
    expect(properties.prefix).toEqual({
      'Fn::Join': [
        '',
        ['/aws/bedrock-agentcore/runtimes/', { 'Fn::GetAtt': ['CodeRuntime', 'AgentRuntimeId'] }, '-'],
      ],
    })
    expect(serialized(properties.defaultGroup)).toContain('DEFAULT')
    const handler = (step.Properties.ServiceToken as { 'Fn::GetAtt': [string, string] })['Fn::GetAtt'][0]
    const role = (body.Resources[handler]!.Properties.Role as { 'Fn::GetAtt': [string, string] })[
      'Fn::GetAtt'
    ][0]
    const statements = resources('AWS::IAM::Policy')
      .filter(([, policy]) => serialized(policy.Properties.Roles).includes(`"Ref":"${role}"`))
      .flatMap(([, policy]) => (policy.Properties.PolicyDocument as Document).Statement)
    for (const statement of statements.filter((s) =>
      actions([s]).some((action) => action === 'logs:CreateLogGroup' || action === 'logs:PutRetentionPolicy')
    ))
      expect(serialized(statement.Resource)).toContain('/aws/bedrock-agentcore/runtimes/milo_code-*')
    expect(actions(statements).filter((action) => action.startsWith('logs:'))).toEqual([
      'logs:CreateLogGroup',
      'logs:CreateLogStream',
      'logs:DescribeLogGroups',
      'logs:PutLogEvents',
      'logs:PutRetentionPolicy',
    ])
  })

  it('adds nothing to the Code Runtime: no trace writes, no span log access, no telemetry exporter', () => {
    const code = statementsFor('CodeRuntimeRole')
    expect(actions(code).filter((action) => /^(xray|cloudwatch):/.test(action))).toEqual([])
    expect(actions(code)).not.toContain('logs:PutResourcePolicy')
    for (const statement of code.filter((s) => actions([s]).some((action) => action.startsWith('logs:'))))
      expect(serialized(statement.Resource)).toContain('/aws/bedrock-agentcore/runtimes/')
    expect(serialized(code)).not.toMatch(/aws\/spans|application-signals|TraceSpans/)
    const runtime = body.Resources.CodeRuntime!.Properties.EnvironmentVariables as Record<string, unknown>
    expect(runtime.DISABLE_ADOT_OBSERVABILITY).toBe('true')
    expect(runtime.MILO_NAMESPACE).toBeUndefined()
    expect(Object.keys(runtime).filter((key) => key.startsWith('OTEL_'))).toEqual([])
  })
})
