import { Template } from 'aws-cdk-lib/assertions'
import { beforeAll, describe, expect, it } from 'vitest'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { testApp } from './support/app.js'

type Resource = {
  Type: string
  Properties: Record<string, unknown>
  DeletionPolicy?: string
  UpdateReplacePolicy?: string
}
let resources: Record<string, Resource>

beforeAll(() => {
  const app = testApp('sign-in')
  const config = { namespace: 'milo', region: 'ap-northeast-1', model: 'global.openai.gpt-6.1-sol' }
  const foundation = new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
  const platform = new PlatformStack(app, 'MiloPlatform', {
    config,
    foundation,
    env: { region: config.region },
  })
  resources = (Template.fromStack(platform).toJSON() as { Resources: Record<string, Resource> }).Resources
})

const pools = () => Object.entries(resources).filter(([, r]) => r.Type === 'AWS::Cognito::UserPool')

describe('the console user pool', () => {
  it('requires a TOTP second factor of every user, with no SMS or email factor and no remembered device', () => {
    const [[, pool]] = pools() as [[string, Resource]]
    expect(pool.Properties.MfaConfiguration).toBe('ON')
    expect(pool.Properties.EnabledMfas).toEqual(['SOFTWARE_TOKEN_MFA'])
    for (const key of ['DeviceConfiguration', 'SmsConfiguration', 'EmailConfiguration', 'UserPoolAddOns'])
      expect(pool.Properties[key], key).toBeUndefined()
    // Email stays the only password recovery, which is why it is no second factor.
    expect(pool.Properties.AccountRecoverySetting).toEqual({
      RecoveryMechanisms: [{ Name: 'verified_email', Priority: 1 }],
    })
  })

  it('takes passwords of 14 characters or more with every character class, and temporary ones for 7 days', () => {
    const [[, pool]] = pools() as [[string, Resource]]
    expect((pool.Properties.Policies as { PasswordPolicy: unknown }).PasswordPolicy).toEqual({
      MinimumLength: 14,
      RequireLowercase: true,
      RequireUppercase: true,
      RequireNumbers: true,
      RequireSymbols: true,
      TemporaryPasswordValidityDays: 7,
    })
  })

  it('stays the same retained pool, so switching MFA on updates it in place', () => {
    // The one pool keeps the logical id of every earlier release and its retention; MFA, the enabled factors and
    // the password policy are properties CloudFormation updates without interruption.
    expect(pools().map(([id, pool]) => [id, pool.DeletionPolicy, pool.UpdateReplacePolicy])).toEqual([
      ['UserPool6BA7E5F2', 'Retain', 'Retain'],
    ])
    const [[, pool]] = pools() as [[string, Resource]]
    expect(pool.Properties).toMatchObject({
      UserPoolName: 'milo-users',
      UsernameAttributes: ['email'],
      DeletionProtection: 'ACTIVE',
      UserPoolTier: 'ESSENTIALS',
    })
    expect(pool.Properties.AliasAttributes).toBeUndefined()
  })
})
