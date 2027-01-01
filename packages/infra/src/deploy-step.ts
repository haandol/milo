import * as cdk from 'aws-cdk-lib'
import type * as iam from 'aws-cdk-lib/aws-iam'
import * as lambda from 'aws-cdk-lib/aws-lambda'
import * as logs from 'aws-cdk-lib/aws-logs'
import type * as s3 from 'aws-cdk-lib/aws-s3'
import type { Construct } from 'constructs'

/** A Lambda zip the installation builder made: where it is and the digest it must have. */
export type LambdaZip = { bucket: s3.IBucket; key: string; codeSha256: string }

/**
 * A deploy-time step: a CloudFormation custom resource that runs one step of the deploy-step executable
 * (`server/crates/deploystep`) in a function of its own, which holds only that step's permissions. The resource
 * names the function and not a version, because CloudFormation refuses to change the function of an existing
 * resource; it runs only after Lambda published a version with exactly the digest of the builder's zip.
 */
export function deployStep(
  stack: cdk.Stack,
  id: string,
  options: {
    step: 'runtime-logs' | 'operator-bootstrap' | 'installation-agent' | 'shared-observability'
    zip: LambdaZip
    description: string
    timeout: cdk.Duration
    properties: Record<string, unknown>
  }
) {
  const group = new logs.LogGroup(stack, `${id}Logs`, {
    retention: logs.RetentionDays.ONE_MONTH,
    removalPolicy: cdk.RemovalPolicy.DESTROY,
  })
  const handler = new lambda.Function(stack, `${id}Function`, {
    runtime: lambda.Runtime.PROVIDED_AL2023,
    architecture: lambda.Architecture.ARM_64,
    handler: 'bootstrap',
    code: lambda.Code.fromBucket(options.zip.bucket, options.zip.key),
    environment: { MILO_DEPLOY_STEP: options.step },
    timeout: options.timeout,
    memorySize: 128,
    description: options.description,
    // A group of its own, kept as long as the installation's component logs and deleted with the stack; the
    // group Lambda would create by itself would never expire.
    logGroup: group,
  })
  // It may write to that group and not create it: the last lines of the step's run at a removal can arrive after the
  // stack deleted the group, and Lambda would make it again, without retention and with no stack to delete it.
  const role = handler.role!.node.defaultChild as iam.CfnRole
  role.managedPolicyArns = undefined
  group.grantWrite(handler)
  const version = new lambda.CfnVersion(stack, `${id}Version`, {
    functionName: handler.functionName,
    codeSha256: options.zip.codeSha256,
  })
  const resource = new cdk.CustomResource(stack, id, {
    serviceToken: handler.functionArn,
    resourceType: `Custom::Milo${id}`,
    properties: options.properties,
  })
  resource.node.addDependency(version)
  const parts: Construct[] = [group, handler, handler.role!, version, resource]
  return { handler, resource, parts }
}
