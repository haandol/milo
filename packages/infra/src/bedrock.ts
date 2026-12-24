import * as cdk from 'aws-cdk-lib'
import * as iam from 'aws-cdk-lib/aws-iam'

/** The installation's exact inference profile, its foundation model and the default project. */
export function bedrockStatements(stack: cdk.Stack, model: string): iam.PolicyStatement[] {
  const profile = stack.formatArn({
    service: 'bedrock',
    resource: 'inference-profile',
    resourceName: model,
    arnFormat: cdk.ArnFormat.SLASH_RESOURCE_NAME,
  })
  const foundation = (region: string) =>
    stack.formatArn({
      service: 'bedrock',
      region,
      account: '',
      resource: 'foundation-model',
      // The profile's scope prefix (`global.`, `us.`, `apac.`, `us-gov.`) is dropped to name the foundation model.
      resourceName: model.slice(model.indexOf('.') + 1),
      arnFormat: cdk.ArnFormat.SLASH_RESOURCE_NAME,
    })
  const project = stack.formatArn({
    service: 'bedrock',
    resource: 'project',
    resourceName: 'default',
    arnFormat: cdk.ArnFormat.SLASH_RESOURCE_NAME,
  })
  return [
    new iam.PolicyStatement({
      actions: ['bedrock:InvokeModel', 'bedrock:InvokeModelWithResponseStream'],
      resources: [profile, foundation(''), foundation(stack.region), project],
    }),
    new iam.PolicyStatement({ actions: ['bedrock:GetInferenceProfile'], resources: [profile] }),
  ]
}
