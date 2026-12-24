import { createRequire } from 'node:module'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const require = createRequire(import.meta.url)
const cognito = require('@aws-sdk/client-cognito-identity-provider')
const secrets = require('@aws-sdk/client-secrets-manager')
const https = require('node:https')
const { handler, totp } = require('../assets/installation-agent/index.cjs')

const USERNAME = 'installation-agent@milo.invalid'
const SECRET = 'arn:aws:secretsmanager:ap-northeast-1:123456789012:secret:agent-AbCdEf'
type User = {
  sub: string
  password: string | null
  permanent: boolean
  invited: boolean
  totp: string | null
  preferred: boolean
}
const TOTP = 'JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP'
let users: Map<string, User>
let challenge: string
let values: Map<string, string>
let calls: string[]
let responses: { Status: string; Data: Record<string, string>; Reason: string }[]
const event = (RequestType: string) => ({
  RequestType,
  ResponseURL: 'https://cloudformation-response.example/',
  StackId: 'stack',
  RequestId: 'request',
  LogicalResourceId: 'InstallationAgentBootstrap',
  ...(RequestType === 'Create' ? {} : { PhysicalResourceId: `installation-agent-${USERNAME}` }),
  ResourceProperties: { userPoolId: 'pool', clientId: 'agent-client', username: USERNAME, secretArn: SECRET },
})

beforeEach(() => {
  vi.stubEnv('AWS_REGION', 'ap-northeast-1')
  users = new Map()
  values = new Map()
  calls = []
  responses = []
  challenge = 'MFA_SETUP'
  vi.spyOn(https, 'request').mockImplementation((...args: unknown[]) => {
    const done = args.find((arg) => typeof arg === 'function') as (response: unknown) => void
    return {
      on: () => undefined,
      end: (body: string) => {
        responses.push(JSON.parse(body))
        done({ resume: () => undefined, on: (_name: string, listener: () => void) => listener() })
      },
    }
  })
  vi.spyOn(cognito.CognitoIdentityProviderClient.prototype, 'send').mockImplementation(
    async (command: unknown) => {
      const input = (command as { input: Record<string, unknown> }).input
      const name = input.Username as string
      calls.push((command as object).constructor.name)
      const missing = () => new cognito.UserNotFoundException({ message: 'missing', $metadata: {} })
      if (command instanceof cognito.AdminGetUserCommand) {
        const user = users.get(name)
        if (!user) throw missing()
        return {
          UserAttributes: [{ Name: 'sub', Value: user.sub }],
          ...(user.totp ? { UserMFASettingList: ['SOFTWARE_TOKEN_MFA'] } : {}),
        }
      }
      if (command instanceof cognito.AdminCreateUserCommand) {
        users.set(name, {
          sub: 'agent-sub',
          password: null,
          permanent: false,
          invited: input.MessageAction !== 'SUPPRESS',
          totp: null,
          preferred: false,
        })
        return { User: { Attributes: [{ Name: 'sub', Value: 'agent-sub' }] } }
      }
      if (command instanceof cognito.AdminDeleteSoftwareTokenCommand) {
        users.get(name)!.totp = null
        return {}
      }
      if (command instanceof cognito.AdminInitiateAuthCommand) {
        // The pool requires MFA: a right password of a user without TOTP is the MFA setup challenge.
        const params = input.AuthParameters as Record<string, string>
        const user = users.get(params.USERNAME!)
        if (input.ClientId !== 'agent-client' || !user || user.password !== params.PASSWORD)
          throw new cognito.NotAuthorizedException({ message: 'no', $metadata: {} })
        return { ChallengeName: user.totp ? 'SOFTWARE_TOKEN_MFA' : challenge, Session: 'setup-session' }
      }
      if (command instanceof cognito.AssociateSoftwareTokenCommand) {
        if (input.Session !== 'setup-session') throw new Error('associated without the challenge session')
        return { SecretCode: TOTP, Session: 'associate-session' }
      }
      if (command instanceof cognito.VerifySoftwareTokenCommand) {
        if (input.Session !== 'associate-session' || input.UserCode !== totp(TOTP, Date.now()))
          return { Status: 'ERROR' }
        users.get(USERNAME)!.totp = TOTP
        return { Status: 'SUCCESS', Session: 'verified-session' }
      }
      if (command instanceof cognito.AdminSetUserMFAPreferenceCommand) {
        const settings = input.SoftwareTokenMfaSettings as { Enabled: boolean; PreferredMfa: boolean }
        users.get(name)!.preferred = settings.Enabled && settings.PreferredMfa
        return {}
      }
      if (command instanceof cognito.AdminSetUserPasswordCommand) {
        const user = users.get(name)
        if (!user) throw missing()
        user.password = input.Password as string
        user.permanent = input.Permanent === true
        return {}
      }
      if (command instanceof cognito.AdminDeleteUserCommand) {
        if (!users.delete(name)) throw missing()
        return {}
      }
      throw new Error('unexpected command')
    }
  )
  vi.spyOn(secrets.SecretsManagerClient.prototype, 'send').mockImplementation(async (command: unknown) => {
    calls.push((command as object).constructor.name)
    if (!(command instanceof secrets.PutSecretValueCommand)) throw new Error('only writes the secret')
    const input = (command as { input: { SecretId: string; SecretString: string } }).input
    values.set(input.SecretId, input.SecretString)
    return {}
  })
})
afterEach(() => vi.unstubAllEnvs())

describe('the installation agent step', () => {
  it('creates the agent without an invitation, registers its TOTP and keeps both secrets only in its secret', async () => {
    await handler(event('Create'))
    expect(responses).toEqual([expect.objectContaining({ Status: 'SUCCESS', Data: { Sub: 'agent-sub' } })])
    const stored = JSON.parse(values.get(SECRET)!) as { password: string; totp: string }
    expect(Object.keys(stored).sort()).toEqual(['password', 'totp'])
    expect(stored.password).toMatch(/^(?=.*[A-Z])(?=.*[a-z])(?=.*\d)(?=.*[^A-Za-z\d]).{40}$/)
    expect(stored.totp).toBe(TOTP)
    expect(users.get(USERNAME)).toEqual({
      sub: 'agent-sub',
      password: stored.password,
      permanent: true,
      invited: false,
      totp: TOTP,
      preferred: true,
    })
    for (const secret of [stored.password, stored.totp])
      expect(JSON.stringify(responses)).not.toContain(secret)
    // The secret is written once both are in place, and never read.
    expect(calls.at(-1)).toBe('PutSecretValueCommand')
    expect(calls.filter((call) => call === 'PutSecretValueCommand')).toHaveLength(1)
    expect(calls).not.toContain('GetSecretValueCommand')
  })

  it('gives an existing agent a new password and a new TOTP on an update and keeps its subject', async () => {
    users.set(USERNAME, {
      sub: 'agent-sub',
      password: 'earlier',
      permanent: true,
      invited: false,
      totp: 'EARLIERTOTPSECRET',
      preferred: true,
    })
    await handler(event('Update'))
    expect(responses[0]).toMatchObject({ Status: 'SUCCESS', Data: { Sub: 'agent-sub' } })
    expect(calls).not.toContain('AdminCreateUserCommand')
    expect(calls).toContain('AdminDeleteSoftwareTokenCommand')
    const stored = JSON.parse(values.get(SECRET)!) as { password: string; totp: string }
    expect(users.get(USERNAME)).toMatchObject({
      password: stored.password,
      totp: stored.totp,
      preferred: true,
    })
    expect(stored.password).not.toBe('earlier')
    expect(stored.totp).not.toBe('EARLIERTOTPSECRET')
  })

  it('removes the agent when it is disabled, and succeeds when it is already gone', async () => {
    users.set(USERNAME, {
      sub: 'agent-sub',
      password: 'kept',
      permanent: true,
      invited: false,
      totp: null,
      preferred: false,
    })
    await handler(event('Delete'))
    expect(users.size).toBe(0)
    await handler(event('Delete'))
    expect(responses.map((response) => response.Status)).toEqual(['SUCCESS', 'SUCCESS'])
    expect(values.size).toBe(0)
  })

  it('fails the deployment with only the error name when a service refuses', async () => {
    vi.mocked(secrets.SecretsManagerClient.prototype.send).mockRejectedValueOnce(
      Object.assign(new Error('private provider detail'), { name: 'AccessDeniedException' })
    )
    await handler(event('Create'))
    expect(responses).toEqual([
      expect.objectContaining({
        Status: 'FAILED',
        Reason: 'Installation agent step failed: AccessDeniedException',
      }),
    ])
    expect(JSON.stringify(responses)).not.toContain('private provider detail')
    expect(values.size).toBe(0)
  })

  it('fails without writing the secret when Cognito does not ask to set up MFA', async () => {
    challenge = 'NEW_PASSWORD_REQUIRED'
    await handler(event('Create'))
    expect(responses).toEqual([
      expect.objectContaining({
        Status: 'FAILED',
        Reason: 'Installation agent step failed: UnexpectedChallenge',
      }),
    ])
    expect(calls).not.toContain('AssociateSoftwareTokenCommand')
    expect(values.size).toBe(0)
  })
})
