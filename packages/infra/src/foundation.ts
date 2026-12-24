import * as cdk from 'aws-cdk-lib'
import * as dsql from 'aws-cdk-lib/aws-dsql'
import * as ecr from 'aws-cdk-lib/aws-ecr'
import * as iam from 'aws-cdk-lib/aws-iam'
import * as secrets from 'aws-cdk-lib/aws-secretsmanager'
import { OMNI_DATA_ACCESS_ID } from './config.js'
import { runtimePrincipal } from './contracts.js'
import { bedrockStatements } from './bedrock.js'
import { deployStep } from './deploy-step.js'
import { imageBuilder } from './image-builder.js'
import { retainedBucket } from './retained-bucket.js'
import { canonicalBackup, canonicalCluster } from './canonical-store.js'

export type Foundation = ReturnType<typeof foundation>

/** Every version of a job object is deleted within this many days of its creation. */
export const JOB_OBJECT_DAYS = 7
/**
 * The days after which a job object's current version expires. Amazon S3 rounds each lifecycle time up to the
 * next UTC midnight (up to a day), creates the delete marker of an expired version asynchronously (within a
 * day) and counts the version left behind from that marker, one day rounded up again: three days on top.
 */
const JOB_OBJECT_CURRENT_DAYS = JOB_OBJECT_DAYS - 3
/** How many images each release image repository keeps, the most recently pushed first. */
export const RELEASE_IMAGES_KEPT = 20

/**
 * Durable resources survive compute replacement; only the control plane receives canonical-data grants. Only the
 * Code Runtime calls a model, the work model `modelId`: a ticket's review is its analysis, worked in a runtime
 * session, so neither the API nor the control steps may invoke any model.
 */
export function foundation(stack: cdk.Stack, namespace: string, modelId: string, emulator = false) {
  // A local emulator has no CloudFormation type for DSQL; its installation names a store that does not exist.
  const cluster: Pick<dsql.CfnCluster, 'attrEndpoint' | 'attrResourceArn'> = emulator
    ? {
        attrEndpoint: 'dsql.emulator.invalid',
        attrResourceArn: stack.formatArn({ service: 'dsql', resource: 'cluster', resourceName: 'emulator' }),
      }
    : new dsql.CfnCluster(stack, 'CanonicalStore', { deletionProtectionEnabled: true })
  if (cluster instanceof dsql.CfnCluster) cluster.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN)
  // The cluster the installation's canonical state is in: the one this stack created, or one an operator
  // restored from a backup and adopted by its identifier.
  const canonicalStore = emulator
    ? { endpoint: cluster.attrEndpoint, arn: cluster.attrResourceArn }
    : canonicalCluster(stack, cluster)
  const artifacts = retainedBucket(stack, 'Artifacts')
  // Job objects carry a round's input and output, repository content and the candidate change included,
  // unredacted, from the Code Runtime to the control service (the model calls the agent trace is built from are
  // metadata only). They are read only while the round is followed,
  // so every version of them is gone within seven days: the current one expires after four (at the next UTC
  // midnight), and the version it leaves behind a day after its delete marker, at the midnight after that.
  // Canonical blobs under `canonical/` are kept.
  artifacts.addLifecycleRule({
    id: 'JobObjects',
    prefix: 'jobs/',
    expiration: cdk.Duration.days(JOB_OBJECT_CURRENT_DAYS),
    noncurrentVersionExpiration: cdk.Duration.days(1),
    abortIncompleteMultipartUploadAfter: cdk.Duration.days(1),
  })
  artifacts.addLifecycleRule({ id: 'JobDeleteMarkers', prefix: 'jobs/', expiredObjectDeleteMarker: true })
  const dataSecret = new secrets.CfnSecret(stack, 'DataSecret', {
    name: `${namespace}/data-encryption`,
    description: 'Control-plane encryption key; never available to generated code or the model runtime.',
    generateSecretString: {
      passwordLength: 64,
      excludePunctuation: true,
      excludeUppercase: true,
      excludeCharacters: 'ghijklmnopqrstuvwxyz',
      requireEachIncludedType: false,
    },
  })
  // Fixed-name resources are kept on deletion and replacement, but a create that rolls back removes them, so
  // a failed first installation leaves no name that blocks the next attempt.
  dataSecret.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN_ON_UPDATE_OR_DELETE)

  // Every built image is pushed under its commit and never replaced, so a repository would grow by one image
  // per release that changes the component. A deployed image is the latest one a release of that component
  // pushed when its deployment succeeded, and Platform's rollback goes back only to the deployment before it;
  // only a build that does not end in a deployment pushes another image, so both stay among the most recent
  // pushes unless many such builds follow in a row. A deployment of an earlier commit builds its image again
  // when it has expired (`unpublishedImages` of `scripts/cloud/deploy/images.mjs`).
  const repository = (id: string, component: string) =>
    new ecr.Repository(stack, id, {
      repositoryName: `${namespace}/${component}`,
      imageScanOnPush: true,
      imageTagMutability: ecr.TagMutability.IMMUTABLE,
      removalPolicy: cdk.RemovalPolicy.RETAIN_ON_UPDATE_OR_DELETE,
      emptyOnDelete: false,
      lifecycleRules: [
        {
          description: `Keeps the ${RELEASE_IMAGES_KEPT} most recently pushed images.`,
          maxImageCount: RELEASE_IMAGES_KEPT,
        },
      ],
    })
  // The `worker` repository holds the control image the dispatcher and conductor steps run: their Go commands
  // with git on the Lambda OS-only runtime.
  const repositories = {
    worker: repository('WorkerRepository', 'worker'),
    runtime: repository('RuntimeRepository', 'runtime'),
  }
  // Lambda's service pulls each image only for the named functions; no execution role needs ECR read access.
  const lambdaPull = (repo: ecr.Repository, names: string[]) =>
    repo.addToResourcePolicy(
      new iam.PolicyStatement({
        principals: [new iam.ServicePrincipal('lambda.amazonaws.com')],
        actions: ['ecr:BatchGetImage', 'ecr:GetDownloadUrlForLayer'],
        conditions: {
          StringEquals: { 'aws:SourceAccount': stack.account },
          ArnLike: {
            'aws:SourceArn': names.flatMap((name) => {
              const arn = stack.formatArn({
                service: 'lambda',
                resource: 'function',
                resourceName: `${namespace}-${name}`,
                arnFormat: cdk.ArnFormat.COLON_RESOURCE_NAME,
              })
              return [arn, `${arn}:*`]
            }),
          },
        },
      })
    )
  lambdaPull(repositories.worker, ['dispatcher', 'conductor-step'])

  const roles = {
    api: new iam.Role(stack, 'ApiRole', { assumedBy: new iam.ServicePrincipal('lambda.amazonaws.com') }),
    worker: new iam.Role(stack, 'WorkerRole', {
      assumedBy: new iam.ServicePrincipal('lambda.amazonaws.com'),
      description:
        'Control steps (dispatcher pass, conductor steps): canonical state, encrypted project credentials, artifacts and the conductor state machine.',
    }),
    runtime: new iam.Role(stack, 'CodeRuntimeRole', {
      assumedBy: runtimePrincipal(stack),
      description:
        'Code Runtime: own image, logs and the selected Bedrock model. Artifacts require job-scoped presigned URLs.',
    }),
  }
  const canonical = new iam.Policy(stack, 'CanonicalAccess', {
    roles: [roles.api, roles.worker],
    statements: [
      new iam.PolicyStatement({
        actions: ['dsql:DbConnect', 'dsql:DbConnectAdmin'],
        resources: [canonicalStore.arn],
      }),
      new iam.PolicyStatement({ actions: ['secretsmanager:GetSecretValue'], resources: [dataSecret.ref] }),
      new iam.PolicyStatement({
        actions: ['s3:GetObject', 's3:GetObjectVersion', 's3:PutObject'],
        resources: [artifacts.arnForObjects('canonical/*'), artifacts.arnForObjects('jobs/*')],
      }),
      // Probe the exact job key after an ambiguous denied read; never grant an unscoped bucket listing.
      new iam.PolicyStatement({
        actions: ['s3:ListBucket'],
        resources: [artifacts.bucketArn],
        conditions: { StringLike: { 's3:prefix': ['jobs/*'] } },
      }),
    ],
  })
  // Operator telemetry: OTLP metrics and run spans to this Region's CloudWatch and X-Ray. The services offer
  // no resource-level scope for these writes. Export is evidence only and never gates work.
  const telemetry = new iam.Policy(stack, 'OperatorTelemetry', {
    roles: [roles.api, roles.worker],
    statements: [
      new iam.PolicyStatement({
        actions: ['cloudwatch:PutMetricData', 'xray:PutTraceSegments', 'xray:PutTelemetryRecords'],
        resources: ['*'],
      }),
    ],
  })
  // Only the API answers the dashboard, so only it reads metrics back.
  const telemetryRead = new iam.Policy(stack, 'OperatorTelemetryRead', {
    roles: [roles.api],
    statements: [
      new iam.PolicyStatement({
        actions: ['cloudwatch:GetMetricData', 'cloudwatch:ListMetrics'],
        resources: ['*'],
      }),
    ],
  })
  const model = new iam.Policy(stack, 'CodeModelAccess', {
    roles: [roles.runtime],
    statements: bedrockStatements(stack, modelId),
  })
  const imagePull = (id: string, role: iam.Role, repo: ecr.Repository) =>
    new iam.Policy(stack, id, {
      roles: [role],
      statements: [
        new iam.PolicyStatement({ actions: ['ecr:GetAuthorizationToken'], resources: ['*'] }),
        new iam.PolicyStatement({
          actions: ['ecr:BatchGetImage', 'ecr:GetDownloadUrlForLayer', 'ecr:BatchCheckLayerAvailability'],
          resources: [repo.repositoryArn],
        }),
      ],
    })
  const runtimePull = imagePull('CodeImagePull', roles.runtime, repositories.runtime)

  return {
    cluster,
    canonicalStore,
    backup: emulator ? null : canonicalBackup(stack, namespace, canonicalStore.arn),
    artifacts,
    dataSecret,
    repositories,
    roles,
    policies: { canonical, model, runtimePull, telemetry, telemetryRead },
    observability: emulator ? null : sharedObservability(stack, namespace),
    builder: imageBuilder(stack, namespace, repositories),
    model: modelId,
    emulator,
  }
}

/** The log group Transaction Search stores spans in; its name is fixed by X-Ray. */
export const SPANS_LOG_GROUP = 'aws/spans'

/**
 * The Region's shared observability: Transaction Search with its `aws/spans` log group, and the Omni domain and
 * the installation's space. They are one per account and Region and may already serve other systems, so a
 * deploy-time step creates only what is missing (spans kept 90 days) and uses what exists unchanged. Deleting
 * the installation leaves them in place. No execution role gains a grant here; the Code Runtime in particular
 * writes no trace.
 */
function sharedObservability(stack: cdk.Stack, namespace: string) {
  // The Omni space Milo's telemetry is read in: an existing one by name, or a new one created under that name.
  const space = new cdk.CfnParameter(stack, 'ObservabilitySpace', {
    type: 'String',
    default: namespace,
    allowedPattern: '^[a-z0-9]+(-[a-z0-9]+)*$',
    minLength: 3,
    maxLength: 64,
    description:
      'CloudWatch Omni space for Milo telemetry in the operating Region. An existing space of this name is used unchanged; otherwise one is created.',
  })
  // Omni reads the account's telemetry through this role; the space keeps referring to it after the stack.
  const dataAccess = new iam.Role(stack, OMNI_DATA_ACCESS_ID, {
    assumedBy: new iam.ServicePrincipal('cloudwatch.amazonaws.com'),
    description: "CloudWatch Omni reads this Region's telemetry for the Milo space.",
  })
  dataAccess.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN)
  ;(dataAccess.node.defaultChild as iam.CfnRole).assumeRolePolicyDocument = {
    Version: '2012-10-17',
    Statement: [
      {
        Effect: 'Allow',
        Principal: { Service: 'cloudwatch.amazonaws.com' },
        Action: ['sts:AssumeRole', 'sts:TagSession', 'sts:SetSourceIdentity', 'sts:SetContext'],
        Condition: { StringEquals: { 'aws:SourceAccount': stack.account } },
      },
    ],
  }
  dataAccess.addToPolicy(
    new iam.PolicyStatement({
      actions: ['cloudwatch:GetRecords', 'cloudwatch:GetDataset'],
      resources: [stack.formatArn({ service: 'cloudwatch', resource: 'dataset', resourceName: 'default' })],
    })
  )
  dataAccess.addToPolicy(
    new iam.PolicyStatement({
      actions: [
        'cloudwatch:GetMetricData',
        'cloudwatch:ListMetrics',
        'cloudwatch:QueryMetrics',
        'cloudwatch:GetOTelEnrichment',
        'observabilityadmin:GetDatasetIntegration',
        'observabilityadmin:ListDatasetIntegrations',
      ],
      resources: ['*'],
      conditions: { StringEquals: { 'aws:RequestedRegion': stack.region } },
    })
  )
  const { handler: ensure, resource } = deployStep(stack, 'SharedObservability', {
    asset: 'shared-observability',
    description: 'Creates the shared observability resources this Region lacks; changes none that exist.',
    timeout: cdk.Duration.minutes(10),
    properties: {
      spaceName: space.valueAsString,
      domainName: `${namespace}-${stack.region}`,
      dataAccessRoleArn: dataAccess.roleArn,
      account: stack.account,
      partition: stack.partition,
    },
  })
  const spans = (name: string) =>
    stack.formatArn({
      service: 'logs',
      resource: 'log-group',
      resourceName: name,
      arnFormat: cdk.ArnFormat.COLON_RESOURCE_NAME,
    })
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['logs:DescribeLogGroups', 'logs:PutResourcePolicy'],
      resources: ['*'],
    })
  )
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['logs:CreateLogGroup', 'logs:PutRetentionPolicy'],
      resources: [spans(SPANS_LOG_GROUP), spans(`${SPANS_LOG_GROUP}:*`)],
    })
  )
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: [
        'xray:GetTraceSegmentDestination',
        'xray:UpdateTraceSegmentDestination',
        'xray:UpdateIndexingRule',
      ],
      resources: ['*'],
    })
  )
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: [
        'cloudwatch:ListDomains',
        'cloudwatch:GetDomain',
        'cloudwatch:CreateDomain',
        'cloudwatch:ListSpaces',
        'cloudwatch:GetSpace',
        'cloudwatch:CreateSpace',
      ],
      resources: ['*'],
      conditions: { StringEquals: { 'aws:RequestedRegion': stack.region } },
    })
  )
  ensure.addToRolePolicy(
    new iam.PolicyStatement({ actions: ['iam:PassRole'], resources: [dataAccess.roleArn] })
  )
  return { resource, dataAccess, ensure }
}
