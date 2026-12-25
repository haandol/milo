// Reading and deleting the retained resources an installation's stacks recorded, by type, with the AWS CLI.
// `find` answers null for a resource that does not exist; `aws` fails on any error.
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

/** Objects one S3 DeleteObjects request takes. */
const DELETE_BATCH = 1000

/** Whether each retained type's resource still exists, and how a confirmed data deletion removes it. */
export function retainedTypes({ aws, find }) {
  const at = (region) => ['--region', region]
  return {
    'AWS::BedrockAgentCore::Runtime': {
      exists: async (id, region) => {
        const runtime = await find(
          'bedrock-agentcore-control',
          'get-agent-runtime',
          '--agent-runtime-id',
          id,
          ...at(region)
        )
        return Boolean(runtime) && !/DELET/.test(runtime.status ?? '')
      },
      remove: (id, region) =>
        aws('bedrock-agentcore-control', 'delete-agent-runtime', '--agent-runtime-id', id, ...at(region)),
    },
    'AWS::Lambda::Version': {
      exists: async (arn, region) =>
        Boolean(await find('lambda', 'get-function-configuration', '--function-name', arn, ...at(region))),
      remove: (arn, region) => aws('lambda', 'delete-function', '--function-name', arn, ...at(region)),
    },
    'AWS::Cognito::UserPool': {
      exists: async (id, region) =>
        Boolean(await find('cognito-idp', 'describe-user-pool', '--user-pool-id', id, ...at(region))),
      remove: async (id, region) => {
        const pool = (await aws('cognito-idp', 'describe-user-pool', '--user-pool-id', id, ...at(region)))
          .UserPool
        // A pool with a domain cannot be deleted; the stack deletes its domain, an interrupted one may not have.
        if (pool?.Domain)
          await aws(
            'cognito-idp',
            'delete-user-pool-domain',
            '--domain',
            pool.Domain,
            '--user-pool-id',
            id,
            ...at(region)
          )
        if (pool?.DeletionProtection === 'ACTIVE')
          await aws(
            'cognito-idp',
            'update-user-pool',
            '--user-pool-id',
            id,
            '--deletion-protection',
            'INACTIVE',
            ...at(region)
          )
        await aws('cognito-idp', 'delete-user-pool', '--user-pool-id', id, ...at(region))
      },
    },
    'AWS::DynamoDB::Table': {
      exists: async (name, region) => {
        const table = (await find('dynamodb', 'describe-table', '--table-name', name, ...at(region)))?.Table
        return Boolean(table) && table.TableStatus !== 'DELETING'
      },
      // DynamoDB keeps a backup of its own of a table with point-in-time recovery for 35 days after this.
      remove: async (name, region) => {
        await aws(
          'dynamodb',
          'update-table',
          '--table-name',
          name,
          '--no-deletion-protection-enabled',
          ...at(region)
        )
        await aws('dynamodb', 'wait', 'table-exists', '--table-name', name, ...at(region))
        await aws('dynamodb', 'delete-table', '--table-name', name, ...at(region))
      },
    },
    'AWS::S3::Bucket': {
      exists: async (bucket, region) =>
        Boolean(await find('s3api', 'get-bucket-location', '--bucket', bucket, ...at(region))),
      // A versioned bucket is empty only without versions and delete markers; each page is deleted and listed again.
      remove: async (bucket, region) => {
        const work = mkdtempSync(join(tmpdir(), 'milo-remove-'))
        try {
          for (;;) {
            const page = await aws(
              's3api',
              'list-object-versions',
              '--bucket',
              bucket,
              '--max-items',
              '1000',
              ...at(region)
            )
            const objects = [...(page?.Versions ?? []), ...(page?.DeleteMarkers ?? [])].map((item) => ({
              Key: item.Key,
              VersionId: item.VersionId,
            }))
            if (!objects.length) break
            // A page may hold up to 1000 versions and as many delete markers; one request deletes at most 1000.
            for (let start = 0; start < objects.length; start += DELETE_BATCH) {
              const request = join(work, 'delete.json')
              writeFileSync(
                request,
                JSON.stringify({ Objects: objects.slice(start, start + DELETE_BATCH), Quiet: true })
              )
              await aws(
                's3api',
                'delete-objects',
                '--bucket',
                bucket,
                '--delete',
                `file://${request}`,
                ...at(region)
              )
            }
          }
        } finally {
          rmSync(work, { recursive: true, force: true })
        }
        await aws('s3api', 'delete-bucket', '--bucket', bucket, ...at(region))
      },
    },
    'AWS::SecretsManager::Secret': {
      exists: async (arn, region) => {
        const secret = await find('secretsmanager', 'describe-secret', '--secret-id', arn, ...at(region))
        return Boolean(secret)
      },
      remove: (arn, region) =>
        aws(
          'secretsmanager',
          'delete-secret',
          '--secret-id',
          arn,
          '--force-delete-without-recovery',
          ...at(region)
        ),
    },
    'AWS::ECR::Repository': {
      exists: async (name, region) =>
        Boolean(await find('ecr', 'describe-repositories', '--repository-names', name, ...at(region))),
      remove: (name, region) =>
        aws('ecr', 'delete-repository', '--repository-name', name, '--force', ...at(region)),
    },
    'AWS::Logs::LogGroup': {
      exists: async (name, region) =>
        (
          (await find('logs', 'describe-log-groups', '--log-group-name-prefix', name, ...at(region)))
            ?.logGroups ?? []
        ).some((group) => group.logGroupName === name),
      remove: (name, region) => aws('logs', 'delete-log-group', '--log-group-name', name, ...at(region)),
    },
    'AWS::IAM::Role': {
      exists: async (name) => Boolean(await find('iam', 'get-role', '--role-name', name)),
      // A role goes only without its policies.
      remove: async (name) => {
        for (const policy of (await aws('iam', 'list-role-policies', '--role-name', name)).PolicyNames ?? [])
          await aws('iam', 'delete-role-policy', '--role-name', name, '--policy-name', policy)
        for (const policy of (await aws('iam', 'list-attached-role-policies', '--role-name', name))
          .AttachedPolicies ?? [])
          await aws('iam', 'detach-role-policy', '--role-name', name, '--policy-arn', policy.PolicyArn)
        // Milo's stacks put no role in an instance profile. One someone else added stays theirs: delete-role then
        // refuses, and the removal stops with that answer instead of changing their profile.
        await aws('iam', 'delete-role', '--role-name', name)
      },
    },
  }
}
