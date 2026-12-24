import * as cdk from 'aws-cdk-lib'
import * as backup from 'aws-cdk-lib/aws-backup'
import type * as dsql from 'aws-cdk-lib/aws-dsql'
import * as events from 'aws-cdk-lib/aws-events'
import { BACKUP_RETENTION, CANONICAL_CLUSTER } from './config.js'

/** The cluster the installation's canonical state is in: its endpoint and ARN. */
export type CanonicalStore = { endpoint: string; arn: string }

/**
 * The installation's canonical cluster: the one this stack created, unless the operator adopted another by its
 * identifier (`CanonicalCluster`), a cluster restored from a backup. The created cluster stays in the stack, kept
 * and deletion-protected, so adopting another never deletes it; its exports, which Platform imports, never change.
 * The installation command checks an adopted cluster and reads its endpoint (`CanonicalClusterEndpoint`).
 */
export function canonicalCluster(
  stack: cdk.Stack,
  created: Pick<dsql.CfnCluster, 'attrEndpoint' | 'attrResourceArn'>
): CanonicalStore {
  const identifier = new cdk.CfnParameter(stack, CANONICAL_CLUSTER.parameter, {
    type: 'String',
    default: '',
    allowedPattern: CANONICAL_CLUSTER.pattern,
    description:
      'Identifier of an Aurora DSQL cluster restored from a backup to adopt as the canonical store; empty keeps the cluster this stack created.',
  })
  const endpoint = new cdk.CfnParameter(stack, CANONICAL_CLUSTER.endpointParameter, {
    type: 'String',
    default: '',
    allowedPattern: CANONICAL_CLUSTER.endpointPattern,
    description: "The adopted cluster's endpoint, as the installation command read it from Aurora DSQL.",
  })
  const adopted = new cdk.CfnCondition(stack, 'CanonicalClusterAdopted', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(identifier.valueAsString, '')),
  })
  return {
    endpoint: cdk.Token.asString(
      cdk.Fn.conditionIf(adopted.logicalId, endpoint.valueAsString, created.attrEndpoint)
    ),
    arn: cdk.Token.asString(
      cdk.Fn.conditionIf(
        adopted.logicalId,
        stack.formatArn({ service: 'dsql', resource: 'cluster', resourceName: identifier.valueAsString }),
        created.attrResourceArn
      )
    ),
  }
}

/**
 * Daily AWS Backup of the canonical cluster into the installation's own vault, each recovery point kept
 * `BackupRetentionDays`. The vault's name is the namespace's with this stack's own suffix, so another
 * installation's vault, or the one a removed installation of the namespace left, is never this one. The vault
 * outlives the stack with its recovery points; the plan and selection go with it. The selection names the cluster
 * by ARN, which AWS Backup includes whatever the account's service opt-in settings are, and none of those
 * account-wide settings is changed. The role is the installation's own and may also restore.
 */
export function canonicalBackup(stack: cdk.Stack, namespace: string, clusterArn: string) {
  const retention = new cdk.CfnParameter(stack, BACKUP_RETENTION.parameter, {
    type: 'Number',
    default: BACKUP_RETENTION.defaultDays,
    minValue: BACKUP_RETENTION.minDays,
    description: 'Days each daily backup of the canonical cluster is kept.',
  })
  const suffix = cdk.Fn.select(0, cdk.Fn.split('-', cdk.Fn.select(2, cdk.Fn.split('/', stack.stackId))))
  const vault = new backup.BackupVault(stack, 'CanonicalBackupVault', {
    backupVaultName: `${namespace}-canonical-${suffix}`,
    removalPolicy: cdk.RemovalPolicy.RETAIN_ON_UPDATE_OR_DELETE,
  })
  const plan = new backup.BackupPlan(stack, 'CanonicalBackupPlan', {
    backupPlanName: `${namespace}-canonical`,
    backupPlanRules: [
      new backup.BackupPlanRule({
        ruleName: 'Daily',
        backupVault: vault,
        scheduleExpression: events.Schedule.cron({ minute: '0', hour: '5' }),
        deleteAfter: cdk.Duration.days(retention.valueAsNumber),
      }),
    ],
  })
  const selection = plan.addSelection('CanonicalCluster', {
    resources: [backup.BackupResource.fromArn(clusterArn)],
    allowRestores: true,
  })
  return { vault, plan, selection, retention }
}
