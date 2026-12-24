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

describe('an emulator installation', () => {
  const alarmsOf = (emulator: boolean) => {
    const app = testApp('emulator')
    const config = {
      namespace: 'milo',
      region: 'us-east-1',
      model: 'global.openai.gpt-6.1-sol',
      ...(emulator ? { emulator } : {}),
    }
    const foundation = new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
    const platform = new PlatformStack(app, 'MiloPlatform', {
      config,
      foundation,
      env: { region: config.region },
    })
    return Object.values(
      Template.fromStack(platform).findResources('AWS::CloudWatch::Alarm') as Record<
        string,
        { Properties: { AlarmName: string; Metrics?: unknown } }
      >
    ).map(({ Properties }) => ({ name: Properties.AlarmName, math: Properties.Metrics !== undefined }))
  }
  it('leaves out only the resources a local emulator cannot create, and keeps every other resource', () => {
    const synth = (emulator: boolean) => {
      const app = testApp('emulator')
      const config = {
        namespace: 'milo',
        region: 'us-east-1',
        model: 'global.openai.gpt-6.1-sol',
        ...(emulator ? { emulator } : {}),
      }
      const foundation = new FoundationStack(app, 'MiloFoundation', {
        config,
        env: { region: config.region },
      })
      const platform = new PlatformStack(app, 'MiloPlatform', {
        config,
        foundation,
        env: { region: config.region },
      })
      const resources = [foundation, platform].flatMap((stack) =>
        Object.values(
          Template.fromStack(stack).toJSON().Resources as Record<
            string,
            { Type: string; Properties: unknown }
          >
        )
      )
      // The emulator has no web ACL association: its distribution names none.
      const distribution = resources.find((r) => r.Type === 'AWS::CloudFront::Distribution')!
      const attached = JSON.stringify(distribution.Properties).includes('"WebACLId"')
      return { types: resources.map((r) => r.Type), attached }
    }
    const { types: real, attached } = synth(false)
    const { types: emulated, attached: emulatorAttached } = synth(true)
    expect([attached, emulatorAttached]).toEqual([true, false])
    const absent = [
      'AWS::DSQL::Cluster',
      'AWS::BedrockAgentCore::Runtime',
      'Custom::MiloSharedObservability',
      // The emulator has no DSQL cluster to back up.
      'AWS::Backup::BackupPlan',
      'AWS::Backup::BackupSelection',
      'AWS::Backup::BackupVault',
      // The emulator has no Code Runtime, so no Code Runtime logs to keep.
      'Custom::MiloCodeRuntimeLogRetention',
    ]
    for (const type of absent) {
      expect(real).toContain(type)
      expect(emulated).not.toContain(type)
    }
    const kept = (types: string[]) =>
      types.filter(
        (type) =>
          !absent.includes(type) &&
          !type.startsWith('AWS::Lambda') &&
          type !== 'AWS::IAM::Role' &&
          type !== 'AWS::IAM::Policy'
      )
    expect([...new Set(kept(emulated))].sort()).toEqual([...new Set(kept(real))].sort())
  })

  it('leaves out only the metric-math alarms a local emulator cannot create', () => {
    const real = alarmsOf(false)
    const emulated = alarmsOf(true)
    expect(real.some((alarm) => alarm.math)).toBe(true)
    expect(emulated.some((alarm) => alarm.math)).toBe(false)
    expect(emulated.map((alarm) => alarm.name).sort()).toEqual(
      real
        .filter((alarm) => !alarm.math)
        .map((alarm) => alarm.name)
        .sort()
    )
  })
})
