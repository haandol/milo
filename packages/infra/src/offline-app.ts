import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import * as cdk from 'aws-cdk-lib'

/**
 * A CDK app that synthesizes offline into `CDK_OUTDIR`, or the package's `outdir` when unset, with cdk.json's CDK
 * feature flags applied by the app itself: no CDK CLI, credentials, account or lookup is required.
 */
export function offlineApp(outdir: string): cdk.App {
  const { context: featureFlags } = JSON.parse(
    readFileSync(new URL('../cdk.json', import.meta.url), 'utf8')
  ) as { context: Record<string, unknown> }
  const app = new cdk.App({
    analyticsReporting: false,
    outdir: process.env.CDK_OUTDIR ?? fileURLToPath(new URL(`../${outdir}`, import.meta.url)),
  })
  for (const [key, value] of Object.entries(featureFlags)) {
    if (app.node.tryGetContext(key) === undefined) app.node.setContext(key, value)
  }
  return app
}

/** Synthesizes the app, refusing an assembly that asks for context lookups; answers its directory. */
export function synthesizeOffline(app: cdk.App): string {
  const assembly = app.synth()
  if (assembly.manifest.missing?.length) throw new Error('Offline synthesis must not request context lookups')
  return assembly.directory
}
