import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import * as cdk from 'aws-cdk-lib'
import * as lambda from 'aws-cdk-lib/aws-lambda'
import * as logs from 'aws-cdk-lib/aws-logs'
import { buildSync } from 'esbuild'

/**
 * A deploy-time step: a CloudFormation custom resource whose handler is `assets/<name>/index.cjs`, bundled
 * with the SDK clients it uses so it never depends on the Lambda runtime's own SDK version.
 */
export function deployStep(
  stack: cdk.Stack,
  id: string,
  options: { asset: string; description: string; timeout: cdk.Duration; properties: Record<string, unknown> }
) {
  const directory = mkdtempSync(join(tmpdir(), `milo-${options.asset}-`))
  buildSync({
    entryPoints: [fileURLToPath(new URL(`../assets/${options.asset}/index.cjs`, import.meta.url))],
    outfile: join(directory, 'index.js'),
    bundle: true,
    minify: true,
    platform: 'node',
    target: 'node26',
    format: 'cjs',
    legalComments: 'none',
  })
  const group = new logs.LogGroup(stack, `${id}Logs`, {
    retention: logs.RetentionDays.ONE_MONTH,
    removalPolicy: cdk.RemovalPolicy.DESTROY,
  })
  const handler = new lambda.Function(stack, `${id}Function`, {
    // aws-cdk-lib names no Node.js 26 runtime yet; Lambda supports nodejs26.x.
    runtime: new lambda.Runtime('nodejs26.x', lambda.RuntimeFamily.NODEJS, { supportsInlineCode: true }),
    architecture: lambda.Architecture.ARM_64,
    handler: 'index.handler',
    code: lambda.Code.fromAsset(directory),
    timeout: options.timeout,
    memorySize: 256,
    description: options.description,
    // A group of its own, kept as long as the installation's component logs and deleted with the stack; the
    // group Lambda would create by itself would never expire.
    logGroup: group,
  })
  const resource = new cdk.CustomResource(stack, id, {
    serviceToken: handler.functionArn,
    resourceType: `Custom::Milo${id}`,
    properties: options.properties,
  })
  return { handler, resource, logs: group }
}
