import { Template } from 'aws-cdk-lib/assertions'
import { beforeAll, describe, expect, it } from 'vitest'
import { BACKUP_RETENTION, CANONICAL_CLUSTER, platformConfig, stackNames } from '../src/config.js'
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

/** One app's stacks for each namespace, side by side in one account and Region; optionally on the emulator. */
function synthesize(namespaces: string[], emulator = false) {
  const app = testApp('canonical-store')
  const stacks = namespaces.map((namespace) => {
    const config = platformConfig(
      (key) => ({ 'milo:namespace': namespace, 'milo:region': env.region, 'milo:emulator': emulator })[key]
    )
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

/** The cluster ARN an adopted identifier names, as the template states it. */
const adoptedArn = {
  'Fn::Join': [
    '',
    [
      'arn:',
      { Ref: 'AWS::Partition' },
      `:dsql:${env.region}:`,
      { Ref: 'AWS::AccountId' },
      ':cluster/',
      { Ref: CANONICAL_CLUSTER.parameter },
    ],
  ],
}
const clusterInUse = {
  'Fn::If': ['CanonicalClusterAdopted', adoptedArn, { 'Fn::GetAtt': ['CanonicalStore', 'ResourceArn'] }],
}

let milo: { foundation: Body; platform: Body }
let team: { foundation: Body; platform: Body }

beforeAll(() => {
  ;[milo, team] = synthesize(['milo', 'team-a']) as [typeof milo, typeof team]
})

describe('the canonical cluster', () => {
  it('keeps the created cluster, retained and deletion-protected, whether or not another is adopted', () => {
    const cluster = only(milo.foundation, 'AWS::DSQL::Cluster')
    expect(cluster.Condition).toBeUndefined()
    expect(cluster.Properties.DeletionProtectionEnabled).toBe(true)
    expect(cluster.DeletionPolicy).toBe('Retain')
    expect(cluster.UpdateReplacePolicy).toBe('Retain')
  })

  it('takes an adopted cluster by identifier, empty by default, and states the cluster in use', () => {
    expect(milo.foundation.Parameters[CANONICAL_CLUSTER.parameter]).toMatchObject({
      Type: 'String',
      Default: '',
      AllowedPattern: CANONICAL_CLUSTER.pattern,
    })
    expect(new RegExp(CANONICAL_CLUSTER.pattern).test('a'.repeat(26))).toBe(true)
    expect(new RegExp(CANONICAL_CLUSTER.pattern).test('A'.repeat(26))).toBe(false)
    expect(new RegExp(CANONICAL_CLUSTER.pattern).test('a'.repeat(25))).toBe(false)
    expect(milo.foundation.Parameters[CANONICAL_CLUSTER.endpointParameter]).toMatchObject({ Default: '' })
    expect(milo.foundation.Conditions?.CanonicalClusterAdopted).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: CANONICAL_CLUSTER.parameter }, ''] }],
    })
    expect(milo.foundation.Outputs?.[CANONICAL_CLUSTER.output]).toEqual({
      Value: {
        'Fn::If': [
          'CanonicalClusterAdopted',
          { Ref: CANONICAL_CLUSTER.endpointParameter },
          { 'Fn::GetAtt': ['CanonicalStore', 'Endpoint'] },
        ],
      },
    })
    // Platform reads it as a parameter: the export it imports stays the created cluster's, so adopting a
    // cluster never changes an export CloudFormation would refuse to change while it is imported.
    expect(milo.foundation.Outputs?.[CANONICAL_CLUSTER.output]?.Export).toBeUndefined()
  })

  it('grants the API and the control steps the cluster in use, and no other', () => {
    const canonical = ofType(milo.foundation, 'AWS::IAM::Policy').find(([id]) =>
      id.startsWith('CanonicalAccess')
    )![1]
    const statements = (canonical.Properties.PolicyDocument as { Statement: Record<string, unknown>[] })
      .Statement
    const connect = statements.filter((statement) => JSON.stringify(statement.Action).includes('dsql:'))
    expect(connect).toHaveLength(1)
    expect(connect[0]!.Resource).toEqual(clusterInUse)
  })

  it("points Platform at the endpoint the command gives it, else at the created cluster's export", () => {
    expect(milo.platform.Parameters[CANONICAL_CLUSTER.platformParameter]).toMatchObject({
      Type: 'String',
      Default: '',
    })
    const endpoints = Object.values(milo.platform.Resources)
      .map(
        (resource) => (resource.Properties.Environment as { Variables?: Record<string, unknown> })?.Variables
      )
      .filter((variables) => variables?.MILO_DSQL_ENDPOINT !== undefined)
      .map((variables) => variables!.MILO_DSQL_ENDPOINT)
    expect(endpoints.length).toBeGreaterThan(0)
    for (const endpoint of endpoints)
      expect(endpoint).toEqual({
        'Fn::If': [
          'CanonicalEndpointGiven',
          { Ref: CANONICAL_CLUSTER.platformParameter },
          { 'Fn::ImportValue': expect.stringContaining('CanonicalStoreEndpoint') },
        ],
      })
    expect(milo.platform.Conditions?.CanonicalEndpointGiven).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: CANONICAL_CLUSTER.platformParameter }, ''] }],
    })
  })
})

describe('the daily backup', () => {
  it('backs the cluster in use up every day, keeping each backup the installation’s retention', () => {
    expect(milo.foundation.Parameters[BACKUP_RETENTION.parameter]).toEqual({
      Type: 'Number',
      Default: 35,
      MinValue: 1,
      Description: expect.any(String),
    })
    const plan = only(milo.foundation, 'AWS::Backup::BackupPlan')
    const rules = (plan.Properties.BackupPlan as { BackupPlanRule: Record<string, unknown>[] }).BackupPlanRule
    expect(rules).toHaveLength(1)
    expect(rules[0]!.ScheduleExpression).toMatch(/^cron\(\d+ \d+ \* \* \? \*\)$/)
    expect(rules[0]!.Lifecycle).toEqual({ DeleteAfterDays: { Ref: BACKUP_RETENTION.parameter } })
    const [vaultId] = ofType(milo.foundation, 'AWS::Backup::BackupVault')[0]!
    expect(rules[0]!.TargetBackupVault).toEqual({ 'Fn::GetAtt': [vaultId, 'BackupVaultName'] })
    const selection = only(milo.foundation, 'AWS::Backup::BackupSelection')
    const chosen = selection.Properties.BackupSelection as Record<string, unknown>
    expect(chosen.Resources).toEqual([clusterInUse])
    expect(chosen.ListOfTags).toBeUndefined()
    expect(chosen.Conditions).toBeUndefined()
  })

  it('keeps the vault, named for the namespace and this stack, after the stack', () => {
    const vault = only(milo.foundation, 'AWS::Backup::BackupVault')
    expect(vault.DeletionPolicy).toBe('RetainExceptOnCreate')
    expect(vault.UpdateReplacePolicy).toBe('Retain')
    const name = JSON.stringify(vault.Properties.BackupVaultName)
    expect(name).toContain('"milo-canonical-"')
    expect(name).toContain('AWS::StackId')
    expect(
      JSON.stringify(only(team.foundation, 'AWS::Backup::BackupVault').Properties.BackupVaultName)
    ).toContain('"team-a-canonical-"')
    const plans = [milo, team].map(
      ({ foundation }) =>
        (only(foundation, 'AWS::Backup::BackupPlan').Properties.BackupPlan as { BackupPlanName: string })
          .BackupPlanName
    )
    expect(new Set(plans).size).toBe(2)
  })

  it('backs up and restores with a role of its own and changes no account-wide backup setting', () => {
    const role = Object.values(milo.foundation.Resources).find(
      (resource) =>
        resource.Type === 'AWS::IAM::Role' &&
        JSON.stringify(resource.Properties.AssumeRolePolicyDocument).includes('backup.amazonaws.com')
    )!
    const managed = JSON.stringify(role.Properties.ManagedPolicyArns)
    expect(managed).toContain('AWSBackupServiceRolePolicyForBackup')
    expect(managed).toContain('AWSBackupServiceRolePolicyForRestores')
    expect(role.Properties.RoleName).toBeUndefined()
    const backupTypes = new Set(
      Object.values(milo.foundation.Resources)
        .map((resource) => resource.Type)
        .filter((type) => type.startsWith('AWS::Backup::'))
    )
    expect([...backupTypes].sort()).toEqual([
      'AWS::Backup::BackupPlan',
      'AWS::Backup::BackupSelection',
      'AWS::Backup::BackupVault',
    ])
    // Nothing else of AWS Backup is touched: no deploy-time step or policy calls its account-wide settings.
    expect(JSON.stringify(milo.foundation)).not.toMatch(/backup:(UpdateRegionSettings|PutBackupVault|\*)/)
  })

  it('has no backup on the emulator', () => {
    const [emulated] = synthesize(['milo'], true)
    expect(
      Object.values(emulated!.foundation.Resources).filter((resource) =>
        resource.Type.startsWith('AWS::Backup')
      )
    ).toEqual([])
    expect(emulated!.foundation.Parameters[BACKUP_RETENTION.parameter]).toBeUndefined()
  })
})
