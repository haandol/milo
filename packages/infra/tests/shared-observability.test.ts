import { createRequire } from 'node:module'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const require = createRequire(import.meta.url)
const logs = require('@aws-sdk/client-cloudwatch-logs')
const xray = require('@aws-sdk/client-xray')
const omni = require('@aws-sdk/client-cloudwatchomni')
const https = require('node:https')
const { handler } = require('../assets/shared-observability/index.cjs')

interface Space {
  spaceId: string
  name: string
  spaceArn: string
  region: string
  ownerAccountId: string
  status: string
}
/** A space as the provider lists it, of this account and Region unless said otherwise. */
const space = (spaceId: string, name: string, more: Partial<Space> = {}): Space => ({
  spaceId,
  name,
  spaceArn: `arn:aws:cloudwatch:space/${spaceId}`,
  region: 'ap-northeast-1',
  ownerAccountId: '123456789012',
  status: 'ACTIVE',
  ...more,
})

/** One Region's shared resources as the provider reports them, and every write the step sends. */
interface Region {
  spans: { logGroupName: string; retentionInDays?: number }[]
  destination: { Destination: string; Status: string }
  domains: { domainId: string; region: string; status: string }[]
  spaces: Space[]
  writes: string[]
  /** Whether X-Ray creates the spans group when Transaction Search is turned on. */
  createsSpans: boolean
}
let region: Region
let responses: { Status: string; Data: Record<string, string>; Reason: string }[]

const account = '123456789012'
const event = (RequestType: string) => ({
  RequestType,
  ResponseURL: 'https://cloudformation-response.example/',
  StackId: 'stack',
  RequestId: 'request',
  LogicalResourceId: 'SharedObservability',
  ResourceProperties: {
    spaceName: 'milo',
    domainName: 'milo-ap-northeast-1',
    dataAccessRoleArn: 'arn:aws:iam::123456789012:role/OmniDataAccess',
    account,
    partition: 'aws',
  },
})
const context = { getRemainingTimeInMillis: () => 600_000 }

beforeEach(() => {
  vi.stubEnv('AWS_REGION', 'ap-northeast-1')
  responses = []
  region = {
    spans: [],
    destination: { Destination: 'XRay', Status: 'ACTIVE' },
    domains: [],
    spaces: [],
    writes: [],
    createsSpans: true,
  }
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
    if (command instanceof logs.DescribeLogGroupsCommand) return { logGroups: region.spans }
    region.writes.push((command as object).constructor.name)
    if (command instanceof logs.PutRetentionPolicyCommand)
      region.spans[0]!.retentionInDays = (
        command as { input: { retentionInDays: number } }
      ).input.retentionInDays
    return {}
  })
  vi.spyOn(xray.XRayClient.prototype, 'send').mockImplementation(async (command: unknown) => {
    if (command instanceof xray.GetTraceSegmentDestinationCommand) return region.destination
    region.writes.push((command as object).constructor.name)
    if (command instanceof xray.UpdateTraceSegmentDestinationCommand) {
      region.destination = { Destination: 'CloudWatchLogs', Status: 'ACTIVE' }
      // Names under `aws/` are reserved: only X-Ray creates the spans group, and without an expiry.
      if (region.createsSpans && region.spans.length === 0) region.spans.push({ logGroupName: 'aws/spans' })
    }
    return {}
  })
  vi.spyOn(omni.CloudWatchOmniClient.prototype, 'send').mockImplementation(async (command: unknown) => {
    const input = (command as { input: Record<string, string> }).input
    if (command instanceof omni.ListDomainsCommand) return { items: region.domains }
    if (command instanceof omni.GetDomainCommand)
      return { domain: region.domains.find((domain) => domain.domainId === input.domainId) }
    if (command instanceof omni.ListSpacesCommand) return { items: region.spaces }
    if (command instanceof omni.GetSpaceCommand)
      return { space: region.spaces.find((space) => space.spaceId === input.spaceId) }
    region.writes.push((command as object).constructor.name)
    if (command instanceof omni.CreateDomainCommand) {
      const domain = { domainId: 'd-milo', region: 'ap-northeast-1', status: 'ACTIVE' }
      region.domains.push(domain)
      return { domain }
    }
    if (region.spaces.some((item) => item.region === 'ap-northeast-1' && item.ownerAccountId === account))
      throw Object.assign(new Error('A space already exists'), { name: 'ConflictException' })
    const created = space('s-milo', input.name!)
    region.spaces.push(created)
    return { space: created }
  })
})
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllEnvs()
})

describe('the Region-wide observability step', () => {
  it('creates in an empty account Transaction Search, a spans group kept 90 days, a domain and the space', async () => {
    await handler(event('Create'), context)
    expect(responses).toEqual([expect.objectContaining({ Status: 'SUCCESS' })])
    expect(region.spans).toEqual([{ logGroupName: 'aws/spans', retentionInDays: 90 }])
    expect(region.destination.Destination).toBe('CloudWatchLogs')
    expect(region.spaces.map((space) => space.name)).toEqual(['milo'])
    expect(responses[0]!.Data).toMatchObject({
      SpansCreated: 'true',
      SpansRetentionInDays: '90',
      TransactionSearchEnabled: 'true',
      DomainCreated: 'true',
      SpaceCreated: 'true',
    })
  })

  it('reports a spans group that X-Ray does not create in time as missing', async () => {
    vi.useFakeTimers()
    region.createsSpans = false
    const done = handler(event('Create'), context)
    await vi.advanceTimersByTimeAsync(65_000)
    await done
    expect(region.writes).not.toContain('PutRetentionPolicyCommand')
    expect(responses[0]).toMatchObject({
      Status: 'SUCCESS',
      Data: { TransactionSearchEnabled: 'true', SpansRetentionInDays: 'missing', SpaceCreated: 'true' },
    })
  })

  it('keeps the retention of a spans group that was there before it turned Transaction Search on', async () => {
    region.spans = [{ logGroupName: 'aws/spans', retentionInDays: 30 }]
    await handler(event('Create'), context)
    expect(region.spans[0]!.retentionInDays).toBe(30)
    expect(responses[0]!.Data).toMatchObject({ SpansCreated: 'false', TransactionSearchEnabled: 'true' })
  })

  it('uses what another system already set up and writes nothing to it', async () => {
    region.spans = [{ logGroupName: 'aws/spans', retentionInDays: 30 }]
    region.destination = { Destination: 'CloudWatchLogs', Status: 'ACTIVE' }
    region.domains = [{ domainId: 'd-shared', region: 'ap-northeast-1', status: 'ACTIVE' }]
    // An account has one space per Region: another system's is used, whatever its name.
    region.spaces = [space('s-shared', 'ops')]
    await handler(event('Update'), context)
    expect(region.writes).toEqual([])
    expect(region.spans[0]!.retentionInDays).toBe(30)
    expect(responses[0]).toMatchObject({
      Status: 'SUCCESS',
      Data: {
        SpansCreated: 'false',
        SpansRetentionInDays: '30',
        DomainId: 'd-shared',
        SpaceId: 's-shared',
        SpaceName: 'ops',
        SpaceCreated: 'false',
      },
    })
  })

  it("adds only the installation's space to a domain that holds spaces of other accounts and Regions", async () => {
    region.domains = [{ domainId: 'd-shared', region: 'ap-northeast-1', status: 'ACTIVE' }]
    region.spaces = [
      space('s-other', 'milo', { ownerAccountId: '210987654321' }),
      space('s-west', 'milo', { region: 'us-west-2' }),
    ]
    await handler(event('Create'), context)
    expect(region.writes.filter((write) => write.includes('Domain'))).toEqual([])
    expect(responses[0]!.Data).toMatchObject({ SpaceId: 's-milo', SpaceCreated: 'true' })
  })

  it('leaves every shared resource in place when the installation is deleted', async () => {
    await handler(event('Delete'), context)
    expect(region.writes).toEqual([])
    expect(responses).toEqual([expect.objectContaining({ Status: 'SUCCESS' })])
  })

  it('fails the deployment with only the error name when the provider refuses', async () => {
    vi.mocked(logs.CloudWatchLogsClient.prototype.send).mockRejectedValueOnce(
      Object.assign(new Error('private provider detail'), { name: 'AccessDeniedException' })
    )
    await handler(event('Create'), context)
    expect(responses).toEqual([
      expect.objectContaining({
        Status: 'FAILED',
        Reason: 'Shared observability failed: AccessDeniedException',
      }),
    ])
    expect(JSON.stringify(responses)).not.toContain('private provider detail')
  })
})
