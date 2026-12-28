import * as cdk from 'aws-cdk-lib'
import * as iam from 'aws-cdk-lib/aws-iam'
import { type LambdaZip, deployStep } from './deploy-step.js'
import type { Foundation } from './foundation.js'

/** The log groups of Transaction Search, spans in the first; X-Ray fixes their names and creates them. */
const SPANS_LOG_GROUP = 'aws/spans'
const APPLICATION_SIGNALS_LOG_GROUP = '/aws/application-signals/data'

/**
 * The Region's shared observability: Transaction Search with its `aws/spans` log group, and the Omni domain and
 * the installation's space. They are one per account and Region and may already serve other systems, so a
 * deploy-time step creates only what is missing (spans kept 90 days) and uses what exists unchanged. Deleting
 * the installation leaves them in place.
 */
export function sharedObservability(stack: cdk.Stack, namespace: string, data: Foundation, zip: LambdaZip) {
  const { handler: ensure } = deployStep(stack, 'SharedObservability', {
    step: 'shared-observability',
    zip,
    description: 'Creates the shared observability resources this Region lacks; changes none that exist.',
    timeout: cdk.Duration.minutes(10),
    properties: {
      spaceName: data.observability.space.valueAsString,
      domainName: `${namespace}-${stack.region}`,
      dataAccessRoleArn: data.observability.dataAccess.roleArn,
      account: stack.account,
      partition: stack.partition,
    },
  })
  const logGroup = (name: string) =>
    stack.formatArn({
      service: 'logs',
      resource: 'log-group',
      resourceName: name,
      arnFormat: cdk.ArnFormat.COLON_RESOURCE_NAME,
    })
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['logs:DescribeLogGroups', 'logs:DescribeResourcePolicies', 'logs:PutResourcePolicy'],
      resources: ['*'],
    })
  )
  // X-Ray creates the two groups of Transaction Search as the caller that turns it on; these statements are the
  // permissions it documents for that caller.
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['logs:CreateLogGroup', 'logs:CreateLogStream', 'logs:PutRetentionPolicy'],
      resources: [SPANS_LOG_GROUP, APPLICATION_SIGNALS_LOG_GROUP].flatMap((name) => [
        logGroup(name),
        logGroup(`${name}:*`),
      ]),
    })
  )
  const signalsRole = stack.formatArn({
    service: 'iam',
    region: '',
    resource: 'role',
    resourceName:
      'aws-service-role/application-signals.cloudwatch.amazonaws.com/AWSServiceRoleForCloudWatchApplicationSignals',
  })
  ensure.addToRolePolicy(
    new iam.PolicyStatement({ actions: ['application-signals:StartDiscovery'], resources: ['*'] })
  )
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['iam:CreateServiceLinkedRole'],
      resources: [signalsRole],
      conditions: { StringLike: { 'iam:AWSServiceName': 'application-signals.cloudwatch.amazonaws.com' } },
    })
  )
  ensure.addToRolePolicy(new iam.PolicyStatement({ actions: ['iam:GetRole'], resources: [signalsRole] }))
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['cloudtrail:CreateServiceLinkedChannel'],
      resources: [
        stack.formatArn({
          service: 'cloudtrail',
          resource: 'channel',
          resourceName: 'aws-service-channel/application-signals/*',
        }),
      ],
    })
  )
  ensure.addToRolePolicy(
    new iam.PolicyStatement({
      actions: [
        'xray:GetTraceSegmentDestination',
        'xray:UpdateTraceSegmentDestination',
        'xray:GetIndexingRules',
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
    new iam.PolicyStatement({ actions: ['iam:PassRole'], resources: [data.observability.dataAccess.roleArn] })
  )
}
