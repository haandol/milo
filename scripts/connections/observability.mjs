// The Region's shared observability, which an installation creates when it is missing and otherwise uses. The
// installation the test makes finds Transaction Search turned on and creates the Omni domain and space; a second
// use of the same step, below, turns Transaction Search on and finds the domain and space.
import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { requireValue } from '../cloud/common.mjs'

export const SHARED_OBSERVABILITY = 'Platform step → X-Ray, CloudWatch Logs and CloudWatch Omni'
const STACK = 'MiloConnectionsObservability'
const STEP = 'Custom::MiloSharedObservability'

/** Turn Transaction Search on as another system of the account would have. */
export async function turnOnTransactionSearch(aws, { account, region }) {
  await aws(
    'logs',
    'put-resource-policy',
    '--policy-name',
    'TransactionSearch',
    '--policy-document',
    JSON.stringify({
      Version: '2012-10-17',
      Statement: [
        {
          Effect: 'Allow',
          Principal: { Service: 'xray.amazonaws.com' },
          Action: 'logs:PutLogEvents',
          Resource: ['aws/spans', '/aws/application-signals/data'].map(
            (name) => `arn:aws:logs:${region}:${account}:log-group:${name}:*`
          ),
          Condition: { StringEquals: { 'aws:SourceAccount': account } },
        },
      ],
    })
  )
  await aws('xray', 'update-trace-segment-destination', '--destination', 'CloudWatchLogs')
}

/** Run the installed step of the Platform stack again, from a stack of its own, in a Region without it. */
export async function sharedObservability({ aws, work, stacks, templates }) {
  const [logicalId, step] = Object.entries(templates.platform.Resources).find(([, { Type }]) => Type === STEP)
  const resource = async (stack, id) =>
    (
      await aws(
        'cloudformation',
        'describe-stack-resource',
        '--stack-name',
        stack,
        '--logical-resource-id',
        id
      )
    ).StackResourceDetail.PhysicalResourceId
  const { account, partition, spaceName, domainName, ServiceToken } = step.Properties
  requireValue(ServiceToken?.['Fn::GetAtt'], `${logicalId} does not name its function`)
  const [roleId] = Object.entries(templates.foundation.Resources).find(
    ([id, { Type }]) => Type === 'AWS::IAM::Role' && id.startsWith('OmniDataAccess')
  )
  const [functionName, roleName, identity] = await Promise.all([
    resource(stacks.platform, ServiceToken['Fn::GetAtt'][0]),
    resource(stacks.foundation, roleId),
    aws('sts', 'get-caller-identity'),
  ])
  requireValue(account && partition && spaceName && domainName, `${logicalId} lost a property`)
  await aws('xray', 'update-trace-segment-destination', '--destination', 'XRay')
  const path = join(work, 'observability.json')
  const reported = ['TransactionSearchEnabled', 'SpansCreated', 'DomainCreated', 'SpaceCreated', 'SpaceName']
  writeFileSync(
    path,
    JSON.stringify({
      Resources: {
        Step: {
          Type: STEP,
          Properties: {
            ServiceToken: {
              'Fn::Sub': `arn:\${AWS::Partition}:lambda:\${AWS::Region}:\${AWS::AccountId}:function:${functionName}`,
            },
            // Another namespace's names: the space and the domain of the first installation are used all the same.
            spaceName: 'another',
            domainName: 'another',
            dataAccessRoleArn: `arn:aws:iam::${identity.Account}:role/${roleName}`,
            account: { Ref: 'AWS::AccountId' },
            partition: { Ref: 'AWS::Partition' },
          },
        },
      },
      Outputs: Object.fromEntries(
        reported.map((name) => [name, { Value: { 'Fn::GetAtt': ['Step', name] } }])
      ),
    })
  )
  await aws('cloudformation', 'create-stack', '--stack-name', STACK, '--template-body', `file://${path}`)
  await aws('cloudformation', 'wait', 'stack-create-complete', '--stack-name', STACK).catch(() => {})
  const [created] = (await aws('cloudformation', 'describe-stacks', '--stack-name', STACK)).Stacks
  requireValue(
    created.StackStatus === 'CREATE_COMPLETE',
    `The step ended ${created.StackStatus}: ${created.StackStatusReason ?? ''}`
  )
  const outputs = Object.fromEntries(created.Outputs.map((one) => [one.OutputKey, one.OutputValue]))
  const { Destination } = await aws('xray', 'get-trace-segment-destination')
  requireValue(
    Destination === 'CloudWatchLogs' &&
      outputs.TransactionSearchEnabled === 'true' &&
      outputs.DomainCreated === 'false' &&
      outputs.SpaceCreated === 'false',
    `The step did not turn Transaction Search on and use the Region's domain and space: ${JSON.stringify(outputs)}`
  )
}
