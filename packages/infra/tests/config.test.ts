import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { platformConfig } from '../src/config.js'

const defaults: Record<string, unknown> = {
  'milo:namespace': 'milo',
  'milo:region': 'ap-northeast-1',
}

describe('offline deployment configuration', () => {
  it('uses managed placement without requiring account-specific availability zones', () => {
    expect(platformConfig(() => undefined)).toEqual({
      namespace: 'milo',
      region: 'ap-northeast-1',
      model: 'global.openai.gpt-6.1-sol',
    })
  })

  it('accepts a regional CLI override without availability-zone configuration', () => {
    const overrides: Record<string, unknown> = {
      ...defaults,
      'milo:region': 'eu-west-1',
    }
    expect(platformConfig((key) => overrides[key])).toEqual({
      namespace: 'milo',
      region: 'eu-west-1',
      model: 'global.openai.gpt-6.1-sol',
    })
  })

  it.each(['us.openai.gpt-6.2', 'apac.openai.gpt-6.2', 'us-gov.openai.gpt-6.2'])(
    'takes another OpenAI inference profile as the installation model: %s',
    (model) => {
      expect(platformConfig((key) => ({ ...defaults, 'milo:model': model })[key]).model).toBe(model)
    }
  )

  it('marks an emulator installation, which leaves out the steps an emulator cannot serve', () => {
    expect(platformConfig((key) => ({ ...defaults, 'milo:emulator': 'true' })[key]).emulator).toBe(true)
    expect(platformConfig((key) => defaults[key]).emulator).toBeUndefined()
  })

  it('keeps the installation defaults out of cdk.json, which holds only CDK feature flags', () => {
    const cdkJson = JSON.parse(readFileSync(new URL('../cdk.json', import.meta.url), 'utf8')) as {
      context: Record<string, unknown>
    }
    expect(Object.keys(cdkJson.context).filter((key) => !key.startsWith('@aws-cdk/'))).toEqual([])
  })

  it.each([
    { 'milo:namespace': '../other' },
    { 'milo:region': 'auto' },
    { 'milo:model': 'anthropic.claude' },
    { 'milo:model': 'global.openai.gpt*' },
    { 'milo:model': 'openai.gpt-6.2' },
  ])('rejects invalid deployment identities: %j', (override) => {
    const values: Record<string, unknown> = { ...defaults, ...override }
    expect(() => platformConfig((key) => values[key])).toThrow()
  })
})
