import { writeFileSync } from 'node:fs'
import { Template } from 'aws-cdk-lib/assertions'
import { describe, expect, it } from 'vitest'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { scratch, testApp } from './support/app.js'

function platform(web?: string) {
  const app = testApp('web')
  const config = {
    namespace: 'milo',
    region: 'us-east-1',
    model: 'global.openai.gpt-6.1-sol',
    ...(web ? { web } : {}),
  }
  const foundation = new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
  return Template.fromStack(
    new PlatformStack(app, 'MiloPlatform', { config, foundation, env: { region: config.region } })
  )
}

describe('console publication', () => {
  it('publishes the built console to the web bucket and invalidates the distribution with the stack', () => {
    const dist = scratch('dist')
    writeFileSync(`${dist}/index.html`, '<!doctype html>')
    const template = platform(dist)
    const [deployment] = Object.values(template.findResources('Custom::CDKBucketDeployment'))
    expect(deployment).toBeDefined()
    expect(JSON.stringify(deployment!.Properties.DestinationBucketName)).toContain('WebAssets')
    expect(JSON.stringify(deployment!.Properties.DistributionId)).toContain('Distribution')
    expect(deployment!.Properties.DistributionPaths).toEqual(['/*'])
    expect(deployment!.Properties.Prune).toBe(true)
    // The publishing function logs to a group that expires with the installation logs, under no fixed name.
    const groups = Object.entries(template.findResources('AWS::Logs::LogGroup'))
    const [entry] = groups.filter(([id]) => id.startsWith('WebAssetsDeploymentLogs'))
    const [id, group] = entry!
    expect(group!.Properties.RetentionInDays).toBe(30)
    expect(group!.Properties.LogGroupName).toBeUndefined()
    const [handler] = Object.values(template.findResources('AWS::Lambda::Function')).filter((fn) =>
      JSON.stringify(fn.Properties.LoggingConfig ?? {}).includes(id)
    )
    expect(handler!.Properties.LoggingConfig).toEqual({ LogGroup: { Ref: id } })
  })

  it('leaves the web bucket alone when only synthesizing', () => {
    expect(Object.keys(platform().findResources('Custom::CDKBucketDeployment'))).toEqual([])
  })
})
