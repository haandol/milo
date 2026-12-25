import * as cdk from 'aws-cdk-lib'
import * as dynamodb from 'aws-cdk-lib/aws-dynamodb'
import { BACKUP_RETENTION, CANONICAL_TABLE } from './config.js'

/**
 * The installation's canonical table: `created`, the one this stack keeps, and `name` and `arn` of the one in use.
 * They are the same unless the operator adopted another by its name (`CanonicalTable`), a table restored to a
 * point in time. The created table stays in the stack, retained and deletion-protected, so adopting another never
 * deletes it; its exports, which Platform imports, never change. Its point-in-time recovery is always on and
 * reaches `BackupRetentionDays` back; an adopted table keeps its own setting, which the installation command checks
 * is on. Its name is generated, so a table an earlier installation of the namespace left is never this one.
 */
export function canonicalTable(stack: cdk.Stack) {
  const retention = new cdk.CfnParameter(stack, BACKUP_RETENTION.parameter, {
    type: 'Number',
    default: BACKUP_RETENTION.defaultDays,
    minValue: BACKUP_RETENTION.minDays,
    maxValue: BACKUP_RETENTION.maxDays,
    description: 'Days back the canonical table can be restored to any point in time of.',
  })
  const name = new cdk.CfnParameter(stack, CANONICAL_TABLE.parameter, {
    type: 'String',
    default: '',
    allowedPattern: CANONICAL_TABLE.pattern,
    description:
      'Name of a DynamoDB table restored from the canonical table to adopt in its place; empty keeps the table this stack created.',
  })
  const adopted = new cdk.CfnCondition(stack, 'CanonicalTableAdopted', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(name.valueAsString, '')),
  })
  const { partition, sort } = CANONICAL_TABLE.keys
  const created = new dynamodb.CfnTable(stack, 'CanonicalStore', {
    billingMode: 'PAY_PER_REQUEST',
    attributeDefinitions: [
      { attributeName: partition, attributeType: 'S' },
      { attributeName: sort, attributeType: 'S' },
    ],
    keySchema: [
      { attributeName: partition, keyType: 'HASH' },
      { attributeName: sort, keyType: 'RANGE' },
    ],
    deletionProtectionEnabled: true,
    pointInTimeRecoverySpecification: {
      pointInTimeRecoveryEnabled: true,
      recoveryPeriodInDays: retention.valueAsNumber,
    },
  })
  created.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN)
  const inUse = (given: string, own: string) =>
    cdk.Token.asString(cdk.Fn.conditionIf(adopted.logicalId, given, own))
  return {
    created,
    name: inUse(name.valueAsString, created.ref),
    arn: inUse(
      stack.formatArn({ service: 'dynamodb', resource: 'table', resourceName: name.valueAsString }),
      created.attrArn
    ),
  }
}
