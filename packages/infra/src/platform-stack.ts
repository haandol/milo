import * as cdk from 'aws-cdk-lib'
import * as iam from 'aws-cdk-lib/aws-iam'
import * as ssm from 'aws-cdk-lib/aws-ssm'
import type { Construct } from 'constructs'
import { INSTALLATION_TAG, type PlatformConfig } from './config.js'
import { alarms } from './alarms.js'
import { RUNTIME_QUALIFIER } from './contracts.js'
import { compute, lambdaZip } from './compute.js'
import type { FoundationStack } from './foundation-stack.js'
import { identity } from './identity.js'
import { ingress } from './ingress.js'
import { sharedObservability } from './observability.js'
import { retainedBucket } from './retained-bucket.js'

/** Account-neutral composition. Only the Edge stack's CloudFront web ACL crosses the Region boundary. */
export class PlatformStack extends cdk.Stack {
  constructor(
    scope: Construct,
    id: string,
    props: cdk.StackProps & { config: PlatformConfig; foundation: FoundationStack }
  ) {
    super(scope, id, props)
    const { namespace } = props.config
    cdk.Tags.of(this).add(INSTALLATION_TAG, namespace)
    const { data } = props.foundation
    const webAclArn = new cdk.CfnParameter(this, 'EdgeWebAclArn', {
      type: 'String',
      allowedPattern: '^arn:aws[a-z-]*:wafv2:us-east-1:[0-9]{12}:global/webacl/[A-Za-z0-9_-]+/[A-Za-z0-9-]+$',
      description: 'CloudFront web ACL output from the us-east-1 Edge stack (WebAclArn).',
    })
    // OAC and its bucket policy share the distribution's stack, with no reverse foundation reference.
    // The place of the user's own management screen. Milo never writes to it.
    const web = retainedBucket(this, 'WebAssets')
    // The installation's address is the distribution's, declared below once the API it fronts is.
    let edge: ReturnType<typeof ingress> | undefined
    const publicUrl = cdk.Lazy.string({ produce: () => edge!.publicUrl })
    // The deploy-time steps run one executable of the builder's, each in a function of its own.
    const steps = lambdaZip(this, 'deploy-steps', 'deployment steps', data.builder.sources).code
    sharedObservability(this, namespace, data, steps)
    // Milo's own execution roles, which may never read the installation agent's password.
    const auth = identity(
      this,
      namespace,
      publicUrl,
      [
        data.roles.api.roleArn,
        data.roles.worker.roleArn,
        data.roles.runtime.roleArn,
        data.builder.project.role!.roleArn,
      ],
      steps
    )
    // The distribution depends on the API's Function URL, which depends on the API, so the API cannot be
    // configured with the distribution's address or with the sign-in client whose callback is on it: it reads
    // both from these records when it starts, as it reads the Code Runtime's. The control steps, which the
    // distribution does not front, are configured with the values themselves.
    const records = {
      publicUrl: `/${namespace}/console/public-url`,
      clientId: `/${namespace}/console/client-id`,
    }
    const { MILO_COGNITO_CLIENT_ID: clientId, ...signIn } = auth.environment
    const recordAccess = new iam.Policy(this, 'ApiConsoleRecords', {
      roles: [data.roles.api],
      statements: [
        new iam.PolicyStatement({
          actions: ['ssm:GetParameter'],
          resources: Object.values(records).map((name) =>
            this.formatArn({
              service: 'ssm',
              resource: 'parameter',
              resourceName: name.slice(1),
              arnFormat: cdk.ArnFormat.SLASH_RESOURCE_NAME,
            })
          ),
        }),
      ],
    })
    const workloads = compute(
      this,
      namespace,
      data,
      { MILO_PUBLIC_URL: publicUrl, ...auth.environment },
      {
        ...signIn,
        MILO_PUBLIC_URL_PARAMETER: records.publicUrl,
        MILO_COGNITO_CLIENT_ID_PARAMETER: records.clientId,
      },
      auth.operatorSubject,
      auth.agent.environment,
      steps
    )
    workloads.goApi.resource.node.addDependency(recordAccess)
    edge = ingress(this, namespace, web, workloads.goApi, webAclArn.valueAsString)
    new ssm.CfnParameter(this, 'ConsoleUrlRecord', {
      name: records.publicUrl,
      type: 'String',
      value: edge.publicUrl,
      description: "The installation's address, which the API reads when it starts.",
    })
    new ssm.CfnParameter(this, 'ConsoleClientRecord', {
      name: records.clientId,
      type: 'String',
      value: clientId,
      description: "The sign-in client of the installation's address, which the API reads when it starts.",
    })
    const alarming = alarms(this, namespace, {
      goApi: workloads.goApi.resource.ref,
      dispatcher: workloads.dispatcher.resource.ref,
      conductorStep: workloads.conductorStep.resource.ref,
      conductorMachineArn: workloads.stateMachine.attrArn,
      dispatchScheduleGroup: workloads.scheduleGroup.ref,
      dispatching: workloads.dispatching,
      canaryWatched: workloads.canaryWatched,
    })
    const output = (id: string, value: string) => {
      const result = new cdk.CfnOutput(this, `${id}Output`, { value })
      result.overrideLogicalId(id)
    }
    output('PublicUrl', edge.publicUrl)
    output('DistributionId', edge.distribution.distributionId)
    output('WebBucket', web.bucketName)
    output('GoApiUrl', edge.url.attrFunctionUrl)
    output('GoApiAliasArn', workloads.goApi.alias.attrAliasArn)
    output('GoApiVersion', workloads.goApi.version.attrVersion)
    output('DispatcherAliasArn', workloads.dispatcher.alias.attrAliasArn)
    output('DispatcherVersion', workloads.dispatcher.version.attrVersion)
    output('ConductorStepAliasArn', workloads.conductorStep.alias.attrAliasArn)
    output('ConductorStepVersion', workloads.conductorStep.version.attrVersion)
    output('ConductorStateMachineArn', workloads.stateMachine.attrArn)
    output('CognitoUserPoolId', auth.pool.userPoolId)
    output('CognitoIssuer', auth.environment.MILO_COGNITO_ISSUER)
    output('CognitoClientId', auth.client.userPoolClientId)
    output('CognitoDomain', auth.environment.MILO_COGNITO_DOMAIN)
    output('CodeRuntimeArn', workloads.runtime.arn)
    output('CodeRuntimeVersion', workloads.runtime.version)
    output('CodeRuntimeQualifier', RUNTIME_QUALIFIER)
    output('AlarmTopicArn', alarming.topic.ref)
  }
}
