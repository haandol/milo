import { readFileSync } from 'node:fs'
import { Template } from 'aws-cdk-lib/assertions'
import { beforeAll, describe, expect, it } from 'vitest'
import { BACKUP_RETENTION, CANONICAL_TABLE, platformConfig, stackNames } from '../src/config.js'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { testApp } from './support/app.js'

type Resource = {
  Type: string
  Properties: Record<string, unknown>
  DeletionPolicy?: string
  UpdateReplacePolicy?: string
  Condition?: string
}
type Body = {
  Resources: Record<string, Resource>
  Parameters: Record<string, Record<string, unknown>>
  Conditions?: Record<string, unknown>
  Outputs?: Record<string, { Value: unknown; Export?: { Name: string } }>
}

// Account-neutral, as the installation's templates are.
const env = { region: 'ap-northeast-1' }

/** One app's stacks for each namespace, side by side in one account and Region. */
function synthesize(namespaces: string[]) {
  const app = testApp('canonical-table')
  const stacks = namespaces.map((namespace) => {
    const config = platformConfig((key) => ({ 'milo:namespace': namespace, 'milo:region': env.region })[key])
    const names = stackNames(namespace)
    const foundation = new FoundationStack(app, names.foundation, { config, env })
    const platform = new PlatformStack(app, names.platform, { config, foundation, env })
    return { foundation, platform }
  })
  return stacks.map(({ foundation, platform }) => ({
    foundation: Template.fromStack(foundation).toJSON() as Body,
    platform: Template.fromStack(platform).toJSON() as Body,
  }))
}

const ofType = (body: Body, type: string) =>
  Object.entries(body.Resources).filter(([, resource]) => resource.Type === type)
const only = (body: Body, type: string) => {
  const found = ofType(body, type)
  expect(found).toHaveLength(1)
  return found[0]![1]
}

/** The table ARN an adopted name gives, as the template states it. */
const adoptedArn = {
  'Fn::Join': [
    '',
    [
      'arn:',
      { Ref: 'AWS::Partition' },
      `:dynamodb:${env.region}:`,
      { Ref: 'AWS::AccountId' },
      ':table/',
      { Ref: CANONICAL_TABLE.parameter },
    ],
  ],
}

let foundation: Body
let platform: Body

beforeAll(() => {
  ;({ foundation, platform } = synthesize(['milo'])[0]!)
})

const canonicalStatements = (body: Body) => {
  const policy = ofType(body, 'AWS::IAM::Policy').find(([id]) => id.startsWith('CanonicalAccess'))![1]
  const document = policy.Properties.PolicyDocument as { Statement: Record<string, unknown>[] }
  return document.Statement.filter((statement) => JSON.stringify(statement.Action).includes('dynamodb:'))
}

describe('the canonical table', () => {
  it('is an on-demand table of the canonical keys alone, under a generated name', () => {
    const table = only(foundation, 'AWS::DynamoDB::Table').Properties
    expect(table.BillingMode).toBe('PAY_PER_REQUEST')
    expect(table.KeySchema).toEqual([
      { AttributeName: 'pk', KeyType: 'HASH' },
      { AttributeName: 'sk', KeyType: 'RANGE' },
    ])
    expect(table.AttributeDefinitions).toEqual([
      { AttributeName: 'pk', AttributeType: 'S' },
      { AttributeName: 'sk', AttributeType: 'S' },
    ])
    // A table an earlier installation of the namespace left keeps its name, which this one must not need.
    expect(table.TableName).toBeUndefined()
  })

  it('has the keys the server reads and writes the table by', () => {
    const source = readFileSync(
      new URL('../../../server/internal/store/table/table.go', import.meta.url),
      'utf8'
    )
    expect(/PartitionKey += "(\w+)"/.exec(source)?.[1]).toBe(CANONICAL_TABLE.keys.partition)
    expect(/SortKey += "(\w+)"/.exec(source)?.[1]).toBe(CANONICAL_TABLE.keys.sort)
  })

  it('is retained and deletion-protected, whether or not another is adopted', () => {
    const table = only(foundation, 'AWS::DynamoDB::Table')
    expect(table.Condition).toBeUndefined()
    expect(table.Properties.DeletionProtectionEnabled).toBe(true)
    expect(table.DeletionPolicy).toBe('Retain')
    expect(table.UpdateReplacePolicy).toBe('Retain')
  })

  it('can always be restored to any point in time of the installation’s recovery period', () => {
    expect(foundation.Parameters[BACKUP_RETENTION.parameter]).toEqual({
      Type: 'Number',
      Default: 35,
      MinValue: 1,
      MaxValue: 35,
      Description: expect.any(String),
    })
    expect(only(foundation, 'AWS::DynamoDB::Table').Properties.PointInTimeRecoverySpecification).toEqual({
      PointInTimeRecoveryEnabled: true,
      RecoveryPeriodInDays: { Ref: BACKUP_RETENTION.parameter },
    })
  })

  it('takes an adopted table by name, empty by default, and states the table in use', () => {
    expect(foundation.Parameters[CANONICAL_TABLE.parameter]).toMatchObject({
      Type: 'String',
      Default: '',
      AllowedPattern: CANONICAL_TABLE.pattern,
    })
    const pattern = new RegExp(CANONICAL_TABLE.pattern)
    for (const name of ['', 'milo-restored', 'Milo_1.restored'])
      expect([name, pattern.test(name)]).toEqual([name, true])
    for (const name of ['ab', 'a'.repeat(256), 'milo/restored', '*'])
      expect([name, pattern.test(name)]).toEqual([name, false])
    expect(foundation.Conditions?.CanonicalTableAdopted).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: CANONICAL_TABLE.parameter }, ''] }],
    })
    // Platform reads it as a parameter: the export it imports stays the created table's, so adopting a table
    // never changes an export CloudFormation would refuse to change while it is imported.
    expect(foundation.Outputs?.[CANONICAL_TABLE.output]).toEqual({
      Value: {
        'Fn::If': ['CanonicalTableAdopted', { Ref: CANONICAL_TABLE.parameter }, { Ref: 'CanonicalStore' }],
      },
    })
  })

  it('grants the API and the control steps the items of the table in use, and no other table', () => {
    const statements = canonicalStatements(foundation)
    expect(statements).toHaveLength(1)
    expect(statements[0]!.Resource).toEqual({
      'Fn::If': ['CanonicalTableAdopted', adoptedArn, { 'Fn::GetAtt': ['CanonicalStore', 'Arn'] }],
    })
    // Items by key and by partition only: no scan, and nothing that changes or deletes the table itself.
    expect([...(statements[0]!.Action as string[])].sort()).toEqual([
      'dynamodb:ConditionCheckItem',
      'dynamodb:DeleteItem',
      'dynamodb:GetItem',
      'dynamodb:PutItem',
      'dynamodb:Query',
      'dynamodb:UpdateItem',
    ])
  })

  it("points Platform at the table the command gives it, else at the created table's export", () => {
    expect(platform.Parameters[CANONICAL_TABLE.platformParameter]).toMatchObject({
      Type: 'String',
      Default: '',
    })
    const tables = Object.values(platform.Resources)
      .map(
        (resource) => (resource.Properties.Environment as { Variables?: Record<string, unknown> })?.Variables
      )
      .filter((variables) => variables?.MILO_TABLE !== undefined)
      .map((variables) => variables!.MILO_TABLE)
    expect(tables).toHaveLength(3)
    for (const table of tables)
      expect(table).toEqual({
        'Fn::If': [
          'CanonicalTableGiven',
          { Ref: CANONICAL_TABLE.platformParameter },
          { 'Fn::ImportValue': expect.stringContaining('CanonicalStore') },
        ],
      })
    expect(platform.Conditions?.CanonicalTableGiven).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: CANONICAL_TABLE.platformParameter }, ''] }],
    })
  })

  it('has no other backup resource', () => {
    expect(JSON.stringify(foundation)).not.toMatch(/AWS::Backup::|"backup:/)
  })
})
