import { createRequire } from 'node:module'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const require = createRequire(import.meta.url)
const logs = require('@aws-sdk/client-cloudwatch-logs')
const https = require('node:https')
const { handler } = require('../assets/runtime-logs/index.cjs')

const PREFIX = '/aws/bedrock-agentcore/runtimes/milo_code-AbCdEf1234-'

/** The account's log groups as CloudWatch Logs reports them, and every write the step sends. */
let groups: { logGroupName: string; retentionInDays?: number }[]
let writes: string[]
let responses: { Status: string; Data: Record<string, string>; Reason: string }[]

const event = (RequestType: string, properties: Record<string, string> = {}) => ({
  RequestType,
  ResponseURL: 'https://cloudformation-response.example/',
  StackId: 'stack',
  RequestId: 'request',
  LogicalResourceId: 'CodeRuntimeLogRetention',
  ResourceProperties: {
    prefix: PREFIX,
    defaultGroup: `${PREFIX}DEFAULT`,
    retentionInDays: '30',
    ...properties,
  },
})

beforeEach(() => {
  vi.stubEnv('AWS_REGION', 'ap-northeast-1')
  responses = []
  writes = []
  groups = [{ logGroupName: '/aws/bedrock-agentcore/runtimes/other_code-Zz9-DEFAULT' }]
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
  vi.spyOn(logs.CloudWatchLogsClient.prototype, 'send').mockImplementation(async (command: unknown) => {
    const input = (command as { input: Record<string, unknown> }).input
    if (command instanceof logs.DescribeLogGroupsCommand)
      return {
        logGroups: groups.filter((group) =>
          group.logGroupName.startsWith(input.logGroupNamePrefix as string)
        ),
      }
    writes.push(`${(command as object).constructor.name} ${input.logGroupName as string}`)
    if (command instanceof logs.CreateLogGroupCommand) {
      if (groups.some((group) => group.logGroupName === input.logGroupName))
        throw new logs.ResourceAlreadyExistsException({ message: 'exists', $metadata: {} })
      groups.push({ logGroupName: input.logGroupName as string })
    }
    if (command instanceof logs.PutRetentionPolicyCommand)
      groups.find((group) => group.logGroupName === input.logGroupName)!.retentionInDays =
        input.retentionInDays as number
    return {}
  })
})
afterEach(() => vi.unstubAllEnvs())

describe("the Code Runtime's log retention step", () => {
  it('creates the default endpoint group before the runtime logs, kept 30 days', async () => {
    await handler(event('Create'))
    expect(responses).toEqual([expect.objectContaining({ Status: 'SUCCESS' })])
    expect(groups).toContainEqual({ logGroupName: `${PREFIX}DEFAULT`, retentionInDays: 30 })
    expect(responses[0]!.Data).toEqual({ LogGroups: '1', RetentionInDays: '30' })
  })

  it("keeps the runtime's groups AgentCore already created without retention, and touches no other runtime's", async () => {
    groups.push({ logGroupName: `${PREFIX}DEFAULT` }, { logGroupName: `${PREFIX}DEFAULT/otel-rt-logs` })
    await handler(event('Update'))
    expect(responses[0]!.Status).toBe('SUCCESS')
    expect(groups.filter((group) => group.logGroupName.startsWith(PREFIX))).toEqual([
      { logGroupName: `${PREFIX}DEFAULT`, retentionInDays: 30 },
      { logGroupName: `${PREFIX}DEFAULT/otel-rt-logs`, retentionInDays: 30 },
    ])
    expect(groups[0]).toEqual({ logGroupName: '/aws/bedrock-agentcore/runtimes/other_code-Zz9-DEFAULT' })
    expect(writes.every((write) => write.includes(PREFIX))).toBe(true)
  })

  it('writes nothing once the retention is kept, and leaves the logs on delete', async () => {
    groups.push({ logGroupName: `${PREFIX}DEFAULT`, retentionInDays: 30 })
    await handler(event('Update'))
    expect(writes).toEqual([`CreateLogGroupCommand ${PREFIX}DEFAULT`])
    writes = []
    await handler(event('Delete'))
    expect(writes).toEqual([])
    expect(responses.map((response) => response.Status)).toEqual(['SUCCESS', 'SUCCESS'])
  })

  it('refuses a group outside the Code Runtime logs and reports only the error name', async () => {
    await handler(event('Create', { prefix: '/aws/lambda/', defaultGroup: '/aws/lambda/x' }))
    expect(writes).toEqual([])
    expect(responses[0]).toMatchObject({
      Status: 'FAILED',
      Reason: 'Code Runtime log retention failed: Error',
    })
    vi.spyOn(logs.CloudWatchLogsClient.prototype, 'send').mockRejectedValue(
      Object.assign(new Error('User arn:aws:iam::123456789012:role/x is not authorized'), {
        name: 'AccessDeniedException',
      })
    )
    await handler(event('Create'))
    expect(responses[1]).toMatchObject({
      Status: 'FAILED',
      Reason: 'Code Runtime log retention failed: AccessDeniedException',
    })
    expect(JSON.stringify(responses)).not.toContain('arn:aws:iam')
  })
})
