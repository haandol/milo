import { createRequire } from 'node:module'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const require = createRequire(import.meta.url)
const cognito = require('@aws-sdk/client-cognito-identity-provider')
const ssm = require('@aws-sdk/client-ssm')
const https = require('node:https')
const { handler } = require('../assets/operator-bootstrap/index.cjs')

let users: Map<string, { sub: string; password: string }>
let parameters: Map<string, string>
let responses: { Status: string; Data: Record<string, string>; Reason: string }[]
const event = (RequestType: string) => ({
  RequestType,
  ResponseURL: 'https://cloudformation-response.example/',
  StackId: 'stack',
  RequestId: 'request',
  LogicalResourceId: 'OperatorBootstrap',
  ResourceProperties: {
    userPoolId: 'pool',
    email: 'operator@example.com',
    parameterName: '/milo/operator/initial-password',
  },
})

beforeEach(() => {
  vi.stubEnv('AWS_REGION', 'ap-northeast-1')
  users = new Map()
  parameters = new Map()
  responses = []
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
      const input = (command as { input: Record<string, string> }).input
      if (command instanceof cognito.AdminGetUserCommand) {
        const user = users.get(input.Username!)
        if (!user) throw new cognito.UserNotFoundException({ message: 'missing', $metadata: {} })
        return { UserAttributes: [{ Name: 'sub', Value: user.sub }] }
      }
      users.set(input.Username!, { sub: 'sub-1', password: input.TemporaryPassword! })
      expect(input.MessageAction).toBe('SUPPRESS')
      return { User: { Attributes: [{ Name: 'sub', Value: 'sub-1' }] } }
    }
  )
  vi.spyOn(ssm.SSMClient.prototype, 'send').mockImplementation(async (command: unknown) => {
    const input = (command as { input: { Name: string; Value: string; Type: string } }).input
    expect(input.Type).toBe('SecureString')
    parameters.set(input.Name, input.Value)
    return {}
  })
})
afterEach(() => vi.unstubAllEnvs())

describe('the first-operator step', () => {
  it('creates the operator without an invitation and keeps its temporary password only in Parameter Store', async () => {
    await handler(event('Create'))
    expect(responses).toEqual([
      expect.objectContaining({ Status: 'SUCCESS', Data: { Sub: 'sub-1', Created: 'true' } }),
    ])
    const password = parameters.get('/milo/operator/initial-password')!
    expect(password).toBe(users.get('operator@example.com')!.password)
    expect(password).toMatch(/^(?=.*[A-Z])(?=.*[a-z])(?=.*\d)(?=.*[^A-Za-z\d]).{24}$/)
    expect(JSON.stringify(responses)).not.toContain(password)
  })

  it('leaves an existing operator and its password alone on a later deployment', async () => {
    users.set('operator@example.com', { sub: 'sub-existing', password: 'chosen-by-the-operator' })
    await handler(event('Update'))
    expect(responses[0]).toMatchObject({ Status: 'SUCCESS', Data: { Sub: 'sub-existing', Created: 'false' } })
    expect(parameters.size).toBe(0)
  })

  it('deletes no user when the step is removed', async () => {
    users.set('operator@example.com', { sub: 'sub-existing', password: 'kept' })
    await handler(event('Delete'))
    expect(users.size).toBe(1)
    expect(responses[0]!.Status).toBe('SUCCESS')
  })

  it('fails the deployment with only the error name when Cognito refuses', async () => {
    vi.mocked(cognito.CognitoIdentityProviderClient.prototype.send).mockRejectedValueOnce(
      Object.assign(new Error('private provider detail'), { name: 'AccessDeniedException' })
    )
    await handler(event('Create'))
    expect(responses).toEqual([
      expect.objectContaining({
        Status: 'FAILED',
        Reason: 'Operator bootstrap failed: AccessDeniedException',
      }),
    ])
    expect(JSON.stringify(responses)).not.toContain('private provider detail')
  })
})
