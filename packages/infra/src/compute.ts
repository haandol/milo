import * as cdk from 'aws-cdk-lib'
import * as agentcore from 'aws-cdk-lib/aws-bedrockagentcore'
import * as events from 'aws-cdk-lib/aws-events'
import * as iam from 'aws-cdk-lib/aws-iam'
import * as lambda from 'aws-cdk-lib/aws-lambda'
import * as logs from 'aws-cdk-lib/aws-logs'
import type * as s3 from 'aws-cdk-lib/aws-s3'
import * as scheduler from 'aws-cdk-lib/aws-scheduler'
import * as sfn from 'aws-cdk-lib/aws-stepfunctions'
import * as ssm from 'aws-cdk-lib/aws-ssm'
import {
  API_STREAM_TIMEOUT_SECONDS,
  LIVE_QUALIFIER,
  RUNTIME_IDLE_SECONDS,
  CODE_SESSION_STORAGE,
  RUNTIME_QUALIFIER,
  RUNTIME_MAX_LIFETIME_SECONDS,
  CONDUCTOR_WAIT_SECONDS,
  CONTROL_EVENT_SOURCE,
  CONTROL_EVENT_TYPE,
  runtimeInvocation,
  sourceCommit,
} from './contracts.js'
import {
  CANARY_PROJECT_PATTERN,
  CANONICAL_CLUSTER,
  CONCURRENCY_RANGE,
  DAILY_TOKEN_LIMIT_RANGE,
  PRICE_PARAMETERS,
  PRICE_PATTERN,
  PROVIDER_ORIGINS_PATTERN,
  SESSION_STORAGE_VALUES,
  SOURCE_ROLE_ARNS_PATTERN,
} from './config.js'
import type { Foundation } from './foundation.js'
import {
  CODE_SHA256_PATTERN,
  CONTROL_COMMANDS,
  LAMBDA_PACKAGES,
  type LambdaPackage,
  lambdaPackageKey,
} from './lambda-packages.js'
import { deployStep } from './deploy-step.js'

/** How long the installation's own component logs are kept: the Lambdas' and the Code Runtime's. */
const LOG_RETENTION = logs.RetentionDays.ONE_MONTH

/**
 * The API and the control steps share canonical state; nothing resident coordinates. Runtime input/output
 * capabilities are supplied per task, never as IAM grants. `publicEnvironment` (the console's address and
 * sign-in) reaches the control steps and the schema initialization; the API gets `apiPublicEnvironment`
 * instead, which names records for what the API's own distribution and sign-in client define, since both
 * depend on the API's Function URL.
 */
export function compute(
  stack: cdk.Stack,
  namespace: string,
  data: Foundation,
  publicEnvironment: Record<string, string>,
  apiPublicEnvironment: Record<string, string>,
  operatorSubject: string,
  apiIdentity: Record<string, string> = {}
) {
  const goApiZip = lambdaZip(stack, 'go-api', 'Go API', data.builder.sources)
  const schemaZip = lambdaZip(stack, 'schema', 'schema initialization', data.builder.sources)
  const workerCommit = sourceCommit(stack, 'Worker')
  const runtimeCommit = sourceCommit(stack, 'Runtime')
  const configCommit = sourceCommit(stack, 'Configuration')
  // A digest of the parameters the installation command passes: changing only a parameter still publishes new
  // Lambda versions, so the live aliases never stay on the previous configuration.
  const deploymentDigest = new cdk.CfnParameter(stack, 'DeploymentDigest', {
    type: 'String',
    default: '',
    allowedPattern: '^(?:[0-9a-f]{16})?$',
    description:
      'Digest of the deployment parameters, set by the installation command; empty when deployed by hand.',
  })
  const dispatchEnabled = new cdk.CfnParameter(stack, 'DispatchEnabled', {
    type: 'String',
    allowedValues: ['true', 'false'],
    default: 'true',
    description:
      'Pause the dispatcher: its schedule, change notifications and conductor-end rule. Running conductors finish their steps.',
  })
  const dispatchCondition = new cdk.CfnCondition(stack, 'DispatchIsEnabled', {
    expression: cdk.Fn.conditionEquals(dispatchEnabled.valueAsString, 'true'),
  })
  const sessionStorage = new cdk.CfnParameter(stack, 'WorkspaceSessionStorage', {
    type: 'String',
    allowedValues: [...SESSION_STORAGE_VALUES],
    default: 'disabled',
    description:
      'Keep a request workspace in AgentCore session storage between its rounds. Enable only where the region offers session storage.',
  })
  const sessionStorageCondition = new cdk.CfnCondition(stack, 'WorkspaceSessionStorageIsEnabled', {
    expression: cdk.Fn.conditionEquals(sessionStorage.valueAsString, 'enabled'),
  })
  const concurrency = new cdk.CfnParameter(stack, 'Concurrency', {
    type: 'Number',
    default: 10,
    minValue: CONCURRENCY_RANGE.min,
    maxValue: CONCURRENCY_RANGE.max,
    description:
      'Installation-wide concurrent work the dispatcher admits and the runtime sessions serving it.',
  })
  // The canonical cluster's endpoint in use, which the installation command reads from Foundation's output on
  // every deployment: an adopted cluster's once one is adopted. Empty, as before the command gives it, is the
  // cluster Foundation created, whose export stays imported so Foundation can always update first.
  const canonicalEndpoint = new cdk.CfnParameter(stack, CANONICAL_CLUSTER.platformParameter, {
    type: 'String',
    default: '',
    allowedPattern: CANONICAL_CLUSTER.endpointPattern,
    description: "Endpoint of the canonical cluster in use, from Foundation's CanonicalEndpoint output.",
  })
  const canonicalEndpointGiven = new cdk.CfnCondition(stack, 'CanonicalEndpointGiven', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(canonicalEndpoint.valueAsString, '')),
  })
  const dailyTokenLimit = new cdk.CfnParameter(stack, 'DailyTokenLimit', {
    type: 'Number',
    default: DAILY_TOKEN_LIMIT_RANGE.default,
    minValue: DAILY_TOKEN_LIMIT_RANGE.min,
    maxValue: DAILY_TOKEN_LIMIT_RANGE.max,
    description:
      'Total tokens the installation may record within 24 hours; while it has, the dispatcher assigns no new work. Running work goes on.',
  })
  const canaryProject = new cdk.CfnParameter(stack, 'CanaryProject', {
    type: 'String',
    default: '',
    allowedPattern: CANARY_PROJECT_PATTERN,
    description:
      'Milo project that receives the daily factory canary request; empty turns the canary off. Only the control steps read it.',
  })
  // The prices a run's cost is estimated at, which only the components that end runs read: empty by default,
  // and no amount is estimated while any is empty.
  const prices = Object.fromEntries(
    Object.entries(PRICE_PARAMETERS).map(([name, price]) => [
      price.environment,
      new cdk.CfnParameter(stack, name, {
        type: 'String',
        default: '',
        allowedPattern: PRICE_PATTERN,
        description: `Price of a run's cost estimate in ${price.unit}: a non-negative decimal, or empty for none. While any price is empty, runs record tokens and time without an amount.`,
      }).valueAsString,
    ])
  )
  const canaryConfigured = new cdk.CfnCondition(stack, 'CanaryIsConfigured', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(canaryProject.valueAsString, '')),
  })
  const operatorSubjects = new cdk.CfnParameter(stack, 'OperatorSubjects', {
    type: 'String',
    default: '',
    allowedPattern: '^(?:[^,\\s]+(?:,[^,\\s]+)*)?$',
    description:
      'Reviewed comma-separated subjects issued by this Cognito pool. Empty disables installation-operator bootstrap; groups grant no authority.',
  })
  const providerOrigins = new cdk.CfnParameter(stack, 'ProviderOrigins', {
    type: 'String',
    default: 'https://api.github.com,https://api.linear.app',
    allowedPattern: PROVIDER_ORIGINS_PATTERN,
    description:
      "Reviewed HTTPS provider origins for the API and control steps, besides the operating Region's CodeCommit and CodeBuild endpoints and IAM, which are always allowed. Runtime validation and provider credentials remain required.",
  })
  const sourceRoles = new cdk.CfnParameter(stack, 'SourceRoleArns', {
    type: 'String',
    default: '',
    allowedPattern: SOURCE_ROLE_ARNS_PATTERN,
    description:
      'Reviewed comma-separated IAM roles that the API and control steps may assume for AWS CodeCommit connections. Empty grants no role assumption; the model Runtime never receives it.',
  })
  const sourceRolesConfigured = new cdk.CfnCondition(stack, 'SourceRolesConfigured', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(sourceRoles.valueAsString, '')),
  })
  // Only the trusted control plane may delegate into reviewed source roles; target trust policies add the external ID.
  const sourceDelegation = new iam.Policy(stack, 'SourceRoleDelegation', {
    roles: [data.roles.api, data.roles.worker],
    statements: [
      new iam.PolicyStatement({
        actions: ['sts:AssumeRole'],
        resources: cdk.Fn.split(',', sourceRoles.valueAsString),
      }),
    ],
  })
  ;(sourceDelegation.node.defaultChild as iam.CfnPolicy).cfnOptions.condition = sourceRolesConfigured
  const base = { MILO_ENVIRONMENT: 'production', MILO_AWS_REGION: stack.region }
  // A component's revisions; its Lambda versions are also described by the parameters' digest.
  const release = (commit: cdk.CfnParameter) => ({
    revision: {
      MILO_REVISION: commit.valueAsString,
      MILO_CONFIGURATION_REVISION: configCommit.valueAsString,
    },
    versionDescription: `${commit.valueAsString}:${configCommit.valueAsString}:${deploymentDigest.valueAsString}`,
  })
  const canonical = {
    ...base,
    // The service namespace the API and the control steps send their telemetry in.
    MILO_NAMESPACE: namespace,
    MILO_STORE: 'dsql',
    MILO_DSQL_ENDPOINT: cdk.Token.asString(
      cdk.Fn.conditionIf(
        canonicalEndpointGiven.logicalId,
        canonicalEndpoint.valueAsString,
        data.cluster.attrEndpoint
      )
    ),
    MILO_DATA_SECRET_ARN: data.dataSecret.ref,
    MILO_ARTIFACT_BUCKET: data.artifacts.bucketName,
    // An AWS-native source works in any Region without an extra parameter: its own endpoints are always allowed.
    MILO_PROVIDER_ORIGINS: cdk.Fn.join(',', [
      providerOrigins.valueAsString,
      `https://codecommit.${stack.region}.amazonaws.com`,
      `https://codebuild.${stack.region}.amazonaws.com`,
      'https://iam.amazonaws.com',
    ]),
  }
  const runtime = managedRuntime(stack, 'CodeRuntime', data.emulator, {
    name: `${namespace.replaceAll('-', '_')}_code`,
    role: data.roles.runtime,
    image: `${data.repositories.runtime.repositoryUri}:${runtimeCommit.valueAsString}`,
    environment: {
      ...base,
      MILO_MODEL_PROVIDER: 'bedrock-runtime',
      MILO_MODEL: data.model,
      MILO_JOB_S3_ORIGIN: `https://${data.artifacts.bucketRegionalDomainName}`,
      // Only its own image revision: an infrastructure-only release leaves the Code Runtime alone, sparing
      // a multi-minute runtime update.
      MILO_REVISION: runtimeCommit.valueAsString,
      MILO_WORKSPACE_CACHE: cdk.Fn.conditionIf(
        sessionStorageCondition.logicalId,
        CODE_SESSION_STORAGE,
        ''
      ).toString(),
    },
  })
  // Session storage is isolated per session; nothing shared across sessions is mounted.
  if (runtime.resource) {
    runtime.resource.filesystemConfigurations = cdk.Fn.conditionIf(
      sessionStorageCondition.logicalId,
      // Values inside an intrinsic are not renamed by CDK, so they are written in CloudFormation's own casing.
      [{ SessionStorage: { MountPath: CODE_SESSION_STORAGE } }],
      cdk.Aws.NO_VALUE
    )
    runtime.resource.node.addDependency(data.policies.runtimePull, data.policies.model)
  }
  new iam.Policy(stack, 'ControlPlaneCodeInvocation', {
    roles: [data.roles.api, data.roles.worker],
    statements: [
      runtimeInvocation(runtime.arn, [
        'bedrock-agentcore:InvokeAgentRuntime',
        'bedrock-agentcore:StopRuntimeSession',
      ]),
    ],
  })
  const codeTarget = {
    MILO_RUNTIME_QUALIFIER: RUNTIME_QUALIFIER,
    MILO_RUNTIME_REVISION: runtimeCommit.valueAsString,
  }
  // The API and the control steps read the Code Runtime's identity from this record when they start instead
  // of referencing the Code Runtime, so a release updates them side by side. The ARN never changes.
  const codeRecordName = `/${namespace}/runtime/code-arn`
  new ssm.CfnParameter(stack, 'CodeRuntimeRecord', {
    name: codeRecordName,
    type: 'String',
    value: runtime.arn,
    description: 'Code Runtime ARN the API and the control steps read when they start.',
  })
  const codeDiscovery = new iam.Policy(stack, 'WorkerCodeDiscovery', {
    roles: [data.roles.api, data.roles.worker],
    statements: [
      new iam.PolicyStatement({
        actions: ['ssm:GetParameter'],
        resources: [
          stack.formatArn({
            service: 'ssm',
            resource: 'parameter',
            resourceName: codeRecordName.slice(1),
            arnFormat: cdk.ArnFormat.SLASH_RESOURCE_NAME,
          }),
        ],
      }),
    ],
  })
  const apiEnvironment = (revision: Record<string, string>) => ({
    ...canonical,
    ...apiPublicEnvironment,
    ...codeTarget,
    MILO_RUNTIME_ARN_PARAMETER: codeRecordName,
    ...revision,
    // Reviewed subjects plus the operator the installation command created, if any.
    MILO_OPERATOR_SUBJECTS: cdk.Fn.join(',', [operatorSubjects.valueAsString, operatorSubject]),
    // The API's cancellations and clean-ups end runs, which freeze their cost estimate at these prices.
    ...prices,
    // The installation agent's client and subject, empty without one: only the API authenticates it.
    ...apiIdentity,
  })
  // The API, which serves every API path: the zip the builder made from its commit.
  const goApiRelease = release(goApiZip.commit)
  const goApi = releasedLambda(stack, 'GoApi', {
    functionName: `${namespace}-go-api`,
    role: data.roles.api,
    code: goApiZip.code,
    versionDescription: goApiRelease.versionDescription,
    environment: apiEnvironment(goApiRelease.revision),
    timeoutSeconds: API_STREAM_TIMEOUT_SECONDS,
    memorySize: 1024,
  })
  const announcement = controlAnnouncement(stack, 'ApiChangeAnnouncement', data.roles.api)
  // Nothing here waits for the Code Runtime: its multi-minute update and the API's run side by side.
  goApi.resource.node.addDependency(
    data.policies.canonical,
    data.policies.telemetry,
    data.policies.telemetryRead,
    codeDiscovery,
    // The API only announces committed changes; the announcement carries no data beyond its namespace and starts
    // a pass of one tick.
    announcement
  )
  // The IAM-only schema initialization the installation command invokes after each Platform deployment: it
  // creates missing schema and deletes or resets nothing. The zip the builder made from its commit.
  const schemaRelease = release(schemaZip.commit)
  const migration = releasedLambda(stack, 'SchemaMigration', {
    functionName: `${namespace}-schema-migration`,
    role: data.roles.api,
    code: schemaZip.code,
    versionDescription: schemaRelease.versionDescription,
    environment: { ...canonical, ...publicEnvironment, ...schemaRelease.revision },
  })
  migration.resource.node.addDependency(data.policies.canonical)
  // The dispatcher pass and the conductor step: the control image's Go commands, with git.
  const workerRelease = release(workerCommit)
  const control = controlSteps(stack, namespace, {
    role: data.roles.worker,
    image: `${data.repositories.worker.repositoryUri}:${workerCommit.valueAsString}`,
    versionDescription: workerRelease.versionDescription,
    environment: {
      ...canonical,
      ...publicEnvironment,
      ...codeTarget,
      MILO_RUNTIME_ARN_PARAMETER: codeRecordName,
      ...workerRelease.revision,
      MILO_CONCURRENCY: concurrency.valueAsString,
      MILO_DAILY_TOKEN_LIMIT: dailyTokenLimit.valueAsString,
      MILO_CANARY_PROJECT: canaryProject.valueAsString,
      ...prices,
    },
    enabled: dispatchCondition,
  })
  // Nothing the control steps wait for references the Code Runtime, so a release updates both side by side:
  // the steps depend on the permission to read its record, not on the record or the invocation policy. On
  // first creation a step that cannot read the record or call the runtime yet is not ready and tries again at
  // its next invocation; callers check the exact expected revision on every call, so a mismatch while a
  // release moves the default endpoint is not ready and is retried.
  for (const step of [control.dispatcher, control.conductorStep])
    step.resource.node.addDependency(
      codeDiscovery,
      data.policies.canonical,
      data.policies.telemetry,
      control.access
    )
  // A scheduled dispatcher pass announces the control jobs it leaves to a pass of their own in the conductor
  // step, the same way and as the same source; it names the namespace and carries no other data either.
  control.dispatcher.resource.node.addDependency(
    controlAnnouncement(stack, 'ControlStepAnnouncement', data.roles.worker)
  )
  return {
    goApi,
    runtime,
    migration,
    dispatcher: control.dispatcher,
    conductorStep: control.conductorStep,
    stateMachine: control.stateMachine,
    scheduleGroup: control.scheduleGroup,
    dispatching: dispatchCondition,
    // The canary's alarm watches the gauge the scheduled dispatcher passes write, so it needs both.
    canaryWatched: new cdk.CfnCondition(stack, 'CanaryIsWatched', {
      expression: cdk.Fn.conditionAnd(canaryConfigured, dispatchCondition),
    }),
  }
}

/**
 * One Lambda zip's release parameters (`LAMBDA_PACKAGES`): the commit it was built from and the digest its
 * version must hold, and the code they name in the builder's bucket.
 */
function lambdaZip(stack: cdk.Stack, component: LambdaPackage, title: string, bucket: s3.IBucket) {
  const names = LAMBDA_PACKAGES[component]
  const commit = sourceCommit(stack, names.commit.replace(/SourceCommit$/, ''))
  const codeSha256 = new cdk.CfnParameter(stack, names.codeSha256, {
    type: 'String',
    allowedPattern: CODE_SHA256_PATTERN,
    description: `Base64 SHA-256 of the ${title} zip the installation builder made from ${names.commit}; Lambda publishes the version only with exactly this code.`,
  })
  return {
    commit,
    code: {
      bucket,
      key: lambdaPackageKey(component, commit.valueAsString),
      codeSha256: codeSha256.valueAsString,
    },
  }
}

/** Put `milo.control` announcements, which carry no data, on the default bus and nothing else. */
function controlAnnouncement(stack: cdk.Stack, id: string, role: iam.Role) {
  return new iam.Policy(stack, id, {
    roles: [role],
    statements: [
      new iam.PolicyStatement({
        actions: ['events:PutEvents'],
        resources: [stack.formatArn({ service: 'events', resource: 'event-bus', resourceName: 'default' })],
        conditions: { StringEquals: { 'events:source': CONTROL_EVENT_SOURCE } },
      }),
    ],
  })
}

/**
 * The event-driven control plane. One Step Functions Standard execution per claimed run advances it: a
 * conductor step, then a short wait or a wait until a retry is due, until the run needs no conductor. The
 * dispatcher pass runs every minute from EventBridge Scheduler and runs each project's tick when its polling
 * interval comes due; a change announcement or a conductor execution's end runs a pass of one tick through the
 * conductor step at once. Neither keeps compute between invocations, and the Code Runtime's identity can do none
 * of this.
 */
function controlSteps(
  stack: cdk.Stack,
  namespace: string,
  props: {
    role: iam.Role
    image: string
    versionDescription: string
    environment: Record<string, string>
    enabled: cdk.CfnCondition
  }
) {
  const stateMachineName = `${namespace}-conductor`
  // Named, not referenced: the conductor step starts executions of the machine that invokes it.
  const stateMachineArn = stack.formatArn({
    service: 'states',
    resource: 'stateMachine',
    resourceName: stateMachineName,
    arnFormat: cdk.ArnFormat.COLON_RESOURCE_NAME,
  })
  const access = new iam.Policy(stack, 'ConductorAccess', {
    roles: [props.role],
    statements: [
      new iam.PolicyStatement({
        actions: ['states:StartExecution', 'states:ListExecutions'],
        resources: [stateMachineArn],
      }),
    ],
  })
  const environment = {
    ...props.environment,
    MILO_CONDUCTOR_STATE_MACHINE_ARN: stateMachineArn,
    // Git keeps its configuration in the only writable directory.
    HOME: '/tmp',
  }
  // Both run from the control image; each function's image command is its Go executable.
  const dispatcher = imageLambda(stack, 'Dispatcher', {
    functionName: `${namespace}-dispatcher`,
    handler: CONTROL_COMMANDS.dispatcher,
    role: props.role,
    image: props.image,
    versionDescription: props.versionDescription,
    environment,
    // One scheduled pass at a time; notifications run their tick through the conductor step instead.
    reservedConcurrency: 1,
    timeoutSeconds: 300,
    memorySize: 1024,
    ephemeralStorage: 4096,
  })
  const conductorStep = imageLambda(stack, 'ConductorStep', {
    functionName: `${namespace}-conductor-step`,
    handler: CONTROL_COMMANDS.conductorStep,
    role: props.role,
    image: props.image,
    versionDescription: props.versionDescription,
    environment,
    timeoutSeconds: 900,
    memorySize: 2048,
    ephemeralStorage: 4096,
  })
  /** A role a service of this account assumes to invoke one alias and nothing else. */
  const invoker = (id: string, service: string, description: string, aliasArn: string) => {
    const role = new iam.Role(stack, `${id}Role`, {
      assumedBy: new iam.ServicePrincipal(service, {
        conditions: { StringEquals: { 'aws:SourceAccount': stack.account } },
      }),
      description,
    })
    const policy = new iam.Policy(stack, `${id}Invoke`, {
      roles: [role],
      statements: [new iam.PolicyStatement({ actions: ['lambda:InvokeFunction'], resources: [aliasArn] })],
    })
    return { role, policy }
  }
  const { role: machineRole, policy: invoke } = invoker(
    'ConductorMachine',
    'states.amazonaws.com',
    'Conductor state machine: invokes the conductor step and nothing else.',
    conductorStep.alias.attrAliasArn
  )
  // Each step answers the next state: the same run and conductor, the step count, and where to go next. A step
  // reads running work once and returns, following it longer only while it ends, stops, stalls or goes unanswered;
  // the Wait states, which hold no compute, do the waiting between steps.
  const definition = {
    Comment: 'Advances one claimed run step by step until it needs no conductor.',
    StartAt: 'Step',
    States: {
      Step: {
        Type: 'Task',
        Resource: 'arn:aws:states:::lambda:invoke',
        // Only the run, the conductor and the step count go in; the previous answer's routing stays out.
        Parameters: {
          FunctionName: conductorStep.alias.attrAliasArn,
          Payload: { 'runId.$': '$.runId', 'conductor.$': '$.conductor', 'loop.$': '$.loop' },
        },
        OutputPath: '$.Payload',
        Retry: [
          {
            ErrorEquals: [
              'Lambda.ServiceException',
              'Lambda.TooManyRequestsException',
              'Lambda.SdkClientException',
            ],
            IntervalSeconds: 2,
            MaxAttempts: 6,
            BackoffRate: 2,
          },
          { ErrorEquals: ['States.ALL'], IntervalSeconds: 10, MaxAttempts: 3, BackoffRate: 2 },
        ],
        Next: 'Route',
      },
      Route: {
        Type: 'Choice',
        Choices: [
          { Variable: '$.next', StringEquals: 'continue', Next: 'Pause' },
          { Variable: '$.next', StringEquals: 'wait', Next: 'WaitUntil' },
        ],
        Default: 'Done',
      },
      Pause: { Type: 'Wait', Seconds: CONDUCTOR_WAIT_SECONDS, Next: 'Step' },
      WaitUntil: { Type: 'Wait', TimestampPath: '$.until', Next: 'Step' },
      Done: { Type: 'Succeed' },
    },
  }
  const stateMachine = new sfn.CfnStateMachine(stack, 'ConductorMachine', {
    stateMachineName,
    stateMachineType: 'STANDARD',
    roleArn: machineRole.roleArn,
    definitionString: stack.toJsonString(definition),
  })
  stateMachine.node.addDependency(invoke)
  const { role: scheduleRole, policy: scheduleInvoke } = invoker(
    'DispatchSchedule',
    'scheduler.amazonaws.com',
    'Dispatcher schedule: invokes the dispatcher pass and nothing else.',
    dispatcher.alias.attrAliasArn
  )
  const state = cdk.Fn.conditionIf(props.enabled.logicalId, 'ENABLED', 'DISABLED').toString()
  // The installation's own schedule group: the Scheduler reports its metrics per group, so the alarms on dropped
  // or failed invocations describe this schedule alone, whatever else the account schedules.
  const scheduleGroup = new scheduler.CfnScheduleGroup(stack, 'DispatchScheduleGroup', { name: namespace })
  const schedule = new scheduler.CfnSchedule(stack, 'DispatchSchedule', {
    // CloudFormation tells schedules apart by name alone, whatever their group, so the name carries the namespace.
    name: `${namespace}-dispatch`,
    groupName: scheduleGroup.ref,
    description: 'Starts a dispatcher pass every minute.',
    scheduleExpression: 'rate(1 minute)',
    flexibleTimeWindow: { mode: 'OFF' },
    state,
    target: {
      arn: dispatcher.alias.attrAliasArn,
      roleArn: scheduleRole.roleArn,
      // The instant each invocation was scheduled for: a pass keeps to the schedule's minutes and hands over
      // before the next scheduled pass, which one at a time could otherwise hold back.
      input: JSON.stringify({ scheduledAt: '<aws.scheduler.scheduled-time>' }),
      retryPolicy: { maximumRetryAttempts: 0 },
    },
  })
  schedule.node.addDependency(scheduleInvoke)
  // Notifications are served by the conductor step, whose concurrency is not reserved: the dispatcher runs one
  // scheduled pass at a time, which stays for the reads and stops it knows are due and would hold a notification's
  // pass back that long. Each
  // runs a pass of one tick that dispatches what the change asks for; serving one again changes nothing.
  const notified = { maximumRetryAttempts: 2, maximumEventAgeInSeconds: 60 }
  const announced = new events.CfnRule(stack, 'DispatchOnChange', {
    description: 'Dispatches what a committed change the API announces asks for, through the conductor step.',
    // Only this installation's announcements: another installation in the account and Region puts the same source
    // and type on the same default bus, and its changes are not this one's to dispatch.
    eventPattern: {
      source: [CONTROL_EVENT_SOURCE],
      'detail-type': [CONTROL_EVENT_TYPE],
      detail: { namespace: [namespace] },
    },
    state,
    targets: [{ id: 'Dispatch', arn: conductorStep.alias.attrAliasArn, retryPolicy: notified }],
  })
  // A run whose conductor ended has only the dispatcher to judge its stop — a cancellation whose announcement
  // was lost, an allowance that ends — so the end of a conductor execution, however it ended, is recorded at once
  // and a pass of one tick judges and dispatches with it; the next tick stays the fallback.
  const conductorEnded = new events.CfnRule(stack, 'DispatchOnConductorEnd', {
    description:
      'Records the end of a conductor execution and dispatches with it, through the conductor step.',
    eventPattern: {
      source: ['aws.states'],
      'detail-type': ['Step Functions Execution Status Change'],
      detail: { status: ['SUCCEEDED', 'FAILED', 'TIMED_OUT', 'ABORTED'], stateMachineArn: [stateMachineArn] },
    },
    state,
    targets: [{ id: 'Record', arn: conductorStep.alias.attrAliasArn, retryPolicy: notified }],
  })
  for (const [id, rule] of [
    ['DispatchOnChangeInvoke', announced],
    ['DispatchOnConductorEndInvoke', conductorEnded],
  ] as const)
    new lambda.CfnPermission(stack, id, {
      action: 'lambda:InvokeFunction',
      functionName: conductorStep.alias.attrAliasArn,
      principal: 'events.amazonaws.com',
      sourceAccount: stack.account,
      sourceArn: rule.attrArn,
    })
  return { dispatcher, conductorStep, stateMachine, scheduleGroup, access }
}

/** AgentCore capacity is eight hours; the application separately enforces each run's accumulated active time and rounds. */
function managedRuntime(
  stack: cdk.Stack,
  id: string,
  emulator: boolean,
  props: {
    name: string
    role: iam.Role
    image: string
    environment: Record<string, string>
  }
) {
  // A local emulator has no CloudFormation type for AgentCore Runtime; its installation names one that does not exist.
  if (emulator)
    return {
      resource: null,
      arn: stack.formatArn({
        service: 'bedrock-agentcore',
        resource: 'runtime',
        resourceName: `${props.name}-emulator`,
      }),
      version: '1',
    }
  const logResource = stack.formatArn({
    service: 'logs',
    resource: 'log-group',
    resourceName: `/aws/bedrock-agentcore/runtimes/${props.name}-*`,
    arnFormat: cdk.ArnFormat.COLON_RESOURCE_NAME,
  })
  const logActions = [
    'logs:CreateLogGroup',
    'logs:CreateLogStream',
    'logs:DescribeLogStreams',
    'logs:PutLogEvents',
  ]
  const logging = new iam.Policy(stack, `${id}Logs`, {
    roles: [props.role],
    statements: [new iam.PolicyStatement({ actions: logActions, resources: [logResource] })],
  })
  const runtime = new agentcore.CfnRuntime(stack, id, {
    agentRuntimeName: props.name,
    agentRuntimeArtifact: { containerConfiguration: { containerUri: props.image } },
    roleArn: props.role.roleArn,
    platformVersion: 'V2',
    protocolConfiguration: 'HTTP',
    networkConfiguration: { networkMode: 'PUBLIC' },
    lifecycleConfiguration: {
      maxLifetime: RUNTIME_MAX_LIFETIME_SECONDS,
      idleRuntimeSessionTimeout: RUNTIME_IDLE_SECONDS,
    },
    environmentVariables: {
      ...props.environment,
      AWS_REGION: stack.region,
      DISABLE_ADOT_OBSERVABILITY: 'true',
    },
  })
  runtime.node.addDependency(logging)
  // Its name is fixed: kept on deletion, removed when the create that made it rolls back.
  runtime.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN_ON_UPDATE_OR_DELETE)
  // AgentCore creates the runtime's log groups without retention; they are this installation's own, so they keep
  // the installation's log retention, whether the runtime has logged yet or not.
  const runtimeLogs = cdk.Fn.join('', ['/aws/bedrock-agentcore/runtimes/', runtime.attrAgentRuntimeId, '-'])
  const { handler: retention } = deployStep(stack, `${id}LogRetention`, {
    asset: 'runtime-logs',
    description: "Keeps the installation's Code Runtime log groups for its log retention.",
    timeout: cdk.Duration.minutes(2),
    properties: {
      prefix: runtimeLogs,
      defaultGroup: cdk.Fn.join('', [runtimeLogs, 'DEFAULT']),
      retentionInDays: LOG_RETENTION,
    },
  })
  retention.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['logs:CreateLogGroup', 'logs:PutRetentionPolicy'],
      resources: [logResource],
    })
  )
  retention.addToRolePolicy(
    new iam.PolicyStatement({ actions: ['logs:DescribeLogGroups'], resources: ['*'] })
  )
  // Callers use AgentCore's default endpoint, which already points at the new version when the update
  // completes; a separately pinned endpoint would add a second multi-minute update per release.
  return { resource: runtime, arn: runtime.attrAgentRuntimeArn, version: runtime.attrAgentRuntimeVersion }
}

/** A Lambda's code: a container image and its command, or a zip from S3 whose version must hold `codeSha256`. */
type LambdaCode = { image: string; handler: string } | { bucket: s3.IBucket; key: string; codeSha256: string }

/** Image updates and reviewed configuration revisions publish a new immutable Lambda version behind live. */
function imageLambda(
  stack: cdk.Stack,
  id: string,
  {
    image,
    handler,
    ...props
  }: Omit<Parameters<typeof releasedLambda>[2], 'code'> & {
    image: string
    handler: string
  }
) {
  return releasedLambda(stack, id, { ...props, code: { image, handler } })
}

/**
 * A new commit, zip or reviewed configuration revision publishes a new immutable Lambda version behind live. A
 * zip runs on the OS-only runtime as its `bootstrap`, and its version is published only with the zip's digest.
 */
function releasedLambda(
  stack: cdk.Stack,
  id: string,
  props: {
    functionName: string
    role: iam.Role
    code: LambdaCode
    versionDescription: string
    environment: Record<string, string>
    reservedConcurrency?: number
    timeoutSeconds?: number
    memorySize?: number
    ephemeralStorage?: number
  }
) {
  const group = new logs.LogGroup(stack, `${id}Logs`, {
    logGroupName: `/aws/lambda/${props.functionName}`,
    retention: LOG_RETENTION,
    removalPolicy: cdk.RemovalPolicy.RETAIN_ON_UPDATE_OR_DELETE,
  })
  const logActions = ['logs:CreateLogStream', 'logs:PutLogEvents']
  const logging = new iam.Policy(stack, `${id}LogAccess`, {
    roles: [props.role],
    statements: [new iam.PolicyStatement({ actions: logActions, resources: [group.logGroupArn] })],
  })
  const code = props.code
  const packaged =
    'image' in code
      ? {
          packageType: 'Image',
          code: { imageUri: code.image },
          imageConfig: { command: [code.handler], workingDirectory: '/var/task' },
        }
      : {
          packageType: 'Zip',
          runtime: 'provided.al2023',
          handler: 'bootstrap',
          code: { s3Bucket: code.bucket.bucketName, s3Key: code.key },
        }
  const fn = new lambda.CfnFunction(stack, `${id}Function`, {
    functionName: props.functionName,
    ...packaged,
    architectures: ['arm64'],
    role: props.role.roleArn,
    timeout: props.timeoutSeconds ?? 30,
    memorySize: props.memorySize ?? 256,
    ephemeralStorage: { size: props.ephemeralStorage ?? 512 },
    reservedConcurrentExecutions: props.reservedConcurrency,
    // The version's own description is part of the configuration, so a new description is a change Lambda
    // publishes as a new version; an identical configuration would be refused as an existing version.
    environment: { variables: { ...props.environment, MILO_VERSION: props.versionDescription } },
    // JSON lines, filtered by level: the Go commands log slog JSON with a `level` field and follow the
    // application level Lambda passes as AWS_LAMBDA_LOG_LEVEL. Embedded Metric Format lines carry no level, which
    // Lambda counts as INFO, so the application level must stay INFO for the alarm metrics to arrive. The system
    // level keeps the START and REPORT lines (INFO).
    loggingConfig: {
      logGroup: group.logGroupName,
      logFormat: 'JSON',
      applicationLogLevel: 'INFO',
      systemLogLevel: 'INFO',
    },
  })
  fn.node.addDependency(logging)
  const version = new lambda.CfnVersion(stack, `${id}Version`, {
    functionName: fn.ref,
    description: props.versionDescription,
    // Lambda refuses to publish a version whose code is not the zip the builder made.
    ...('codeSha256' in code ? { codeSha256: code.codeSha256 } : {}),
  })
  version.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN)
  const alias = new lambda.CfnAlias(stack, `${id}Alias`, {
    name: LIVE_QUALIFIER,
    functionName: fn.ref,
    functionVersion: version.attrVersion,
  })
  return { resource: fn, version, alias }
}
