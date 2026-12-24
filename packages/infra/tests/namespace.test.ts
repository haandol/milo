import { describe, expect, it } from 'vitest'
import {
  INSTALLATION_TAG,
  NAMESPACE_PATTERN,
  installationMarkers,
  isOmniDataAccess,
  platformConfig,
  stackNames,
} from '../src/config.js'
import { EdgeStack } from '../src/edge-stack.js'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { testApp } from './support/app.js'

type Resource = { Type: string; Properties?: Record<string, unknown> }

/** Both namespaces' stacks in one app, in one account and Region, the way two installations sit side by side. */
function synthesize(namespaces: string[]) {
  const app = testApp('namespace')
  const env = { account: '123456789012', region: 'ap-northeast-1' }
  const installations = namespaces.map((namespace) => {
    const config = platformConfig((key) => ({ 'milo:namespace': namespace, 'milo:region': env.region })[key])
    const names = stackNames(namespace)
    const edge = new EdgeStack(app, names.edge, { namespace, env: { ...env, region: 'us-east-1' } })
    const foundation = new FoundationStack(app, names.foundation, { config, env })
    const platform = new PlatformStack(app, names.platform, { config, foundation, env })
    return { namespace, stacks: { edge, foundation, platform } }
  })
  const assembly = app.synth()
  return installations.map(({ namespace, stacks }) => ({
    namespace,
    tags: Object.fromEntries(
      Object.entries(stacks).map(([role, stack]) => [role, assembly.getStackByName(stack.stackName).tags])
    ) as Record<'edge' | 'foundation' | 'platform', Record<string, string>>,
    templates: Object.fromEntries(
      Object.entries(stacks).map(([role, stack]) => [
        role,
        assembly.getStackByName(stack.stackName).template as { Resources: Record<string, Resource> },
      ])
    ) as Record<'edge' | 'foundation' | 'platform', { Resources: Record<string, Resource> }>,
  }))
}

// Names scoped inside another resource (an inline policy, an alias of its function), or that are not names at
// all, cannot collide across installations. A schedule's name is not scoped by its group: CloudFormation refuses
// a second schedule of the same name in another stack.
const SCOPED = new Set(['PolicyName', 'MetricName', 'DisplayName', 'StageName'])
const SCOPED_TYPES = new Set(['AWS::Lambda::Alias'])

/**
 * Every fixed name a template gives a resource: a resource's own name property, or the name in its
 * configuration block (CloudFront's origin access control and origin request policy).
 */
function fixedNames(template: { Resources: Record<string, Resource> }): string[] {
  const names: string[] = []
  const add = (properties: Record<string, unknown>, nested: boolean) => {
    for (const [key, value] of Object.entries(properties)) {
      if (typeof value === 'string' && /Name$|^Domain$/.test(key) && !SCOPED.has(key)) names.push(value)
      else if (!nested && key.endsWith('Config') && value && typeof value === 'object')
        add(value as Record<string, unknown>, true)
    }
  }
  for (const resource of Object.values(template.Resources))
    if (!SCOPED_TYPES.has(resource.Type)) add(resource.Properties ?? {}, false)
  return names
}

describe('installation namespaces', () => {
  it('keeps the default stack names and derives the others from the namespace', () => {
    expect(stackNames('milo')).toEqual({
      edge: 'MiloEdge',
      foundation: 'MiloFoundation',
      platform: 'MiloPlatform',
    })
    expect(stackNames('team-a').foundation).toBe('TeamAFoundation')
    expect(stackNames('prod-2').platform).toBe('Prod-2Platform')
  })

  it('gives distinct namespaces distinct stack names', () => {
    const namespaces = [
      'a1',
      'a-1',
      'ab-c',
      'a-bc',
      'abc',
      'team-a1',
      'team-a-1',
      'teama',
      'team-a',
      'x-1-2',
      'x-12',
    ]
    const names = namespaces.map((namespace) => stackNames(namespace).platform)
    expect(new Set(names).size).toBe(namespaces.length)
    for (const name of names) expect(name).toMatch(/^[A-Za-z][-A-Za-z0-9]{0,127}$/)
  })

  it.each(['Milo', 'team_a', 'team-', 'team--a', '2team', 'a', 'a'.repeat(31), '-milo'])(
    'refuses the namespace %s',
    (namespace) => {
      expect(NAMESPACE_PATTERN.test(namespace)).toBe(false)
      expect(() => stackNames(namespace)).toThrow()
      expect(() => platformConfig((key) => ({ 'milo:namespace': namespace })[key])).toThrow()
    }
  )

  it('shares no fixed resource name between two namespaces in one account and Region', () => {
    const [first, second] = synthesize(['milo', 'team-a'])
    for (const role of ['edge', 'foundation', 'platform'] as const) {
      const mine = fixedNames(first!.templates[role])
      const theirs = new Set(fixedNames(second!.templates[role]))
      expect(mine.length).toBeGreaterThan(0)
      expect(mine.filter((name) => theirs.has(name))).toEqual([])
    }
  })

  it("declares the namespace's own marker in each stack, which the removal command checks", () => {
    for (const { namespace, templates } of synthesize(['team-a'])) {
      const markers = installationMarkers(namespace)
      for (const role of ['edge', 'foundation', 'platform'] as const) {
        const marker = markers[role]
        expect(
          Object.values(templates[role].Resources).filter(
            (resource) =>
              resource.Type === marker.type && resource.Properties?.[marker.property] === marker.value
          )
        ).toHaveLength(1)
      }
      // The removal command keeps the Omni space's role by its logical ID.
      expect(
        Object.entries(templates.foundation.Resources)
          .filter(([, resource]) => resource.Type === 'AWS::IAM::Role')
          .map(([id]) => id)
          .filter(isOmniDataAccess)
      ).toHaveLength(1)
    }
  })

  it("tags each stack and its resources with the namespace's cost allocation tag", () => {
    for (const { namespace, tags, templates } of synthesize(['milo', 'team-a'])) {
      const markers = installationMarkers(namespace)
      for (const role of ['edge', 'foundation', 'platform'] as const) {
        // cdk deploy gives CloudFormation the stack's tags, which it passes on to every resource that takes them.
        expect(tags[role][INSTALLATION_TAG]).toBe(namespace)
        const marker = markers[role]
        const resource = Object.values(templates[role].Resources).find(
          (resource) =>
            resource.Type === marker.type && resource.Properties?.[marker.property] === marker.value
        )
        expect(resource?.Properties?.Tags).toContainEqual({ Key: INSTALLATION_TAG, Value: namespace })
      }
    }
  })
})
