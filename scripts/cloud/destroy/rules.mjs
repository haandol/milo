// Pure rules of the removal command: its arguments, the stacks it deletes and in which order, which stack is
// the namespace's own, the retained resources a stack recorded, and which of them a confirmed data deletion
// removes.
import { RETAINED_ON_DELETE, requireValue } from '../common.mjs'
import {
  DEFAULT_NAMESPACE,
  NAMESPACE_PATTERN,
  installationMarkers,
  isOmniDataAccess,
  stackNames,
} from '../../../packages/infra/src/config.ts'

/**
 * The retained resource types a confirmed data deletion removes, in the order it removes them: what uses a
 * resource goes before it (the Code Runtime before its role and image repository).
 */
export const DELETABLE_TYPES = [
  'AWS::BedrockAgentCore::Runtime',
  'AWS::Lambda::Version',
  'AWS::Cognito::UserPool',
  'AWS::DynamoDB::Table',
  'AWS::S3::Bucket',
  'AWS::SecretsManager::Secret',
  'AWS::ECR::Repository',
  'AWS::Logs::LogGroup',
  'AWS::IAM::Role',
]

/** Why a retained resource stays even with its data deleted, by rule; null when it may go. */
export function keepReason(resource) {
  if (resource.type === 'AWS::IAM::Role' && isOmniDataAccess(resource.logicalId))
    return 'the CloudWatch Omni space reads telemetry with it, and removal never deletes the space'
  if (!DELETABLE_TYPES.includes(resource.type)) return 'removal has no data deletion for this type'
  return null
}

/**
 * The command's options: `--namespace` (default `milo`), `--delete-data`, and `--confirm <namespace>`, which
 * answers the data deletion's confirmation without a prompt.
 */
export function parseRemovalArguments(argv) {
  const values = { namespace: DEFAULT_NAMESPACE, deleteData: false, confirm: '' }
  for (let index = 0; index < argv.length; index++) {
    const option = argv[index]
    if (option === '--delete-data') {
      values.deleteData = true
      continue
    }
    const key = { '--namespace': 'namespace', '--confirm': 'confirm' }[option]
    requireValue(
      key && argv[index + 1] && !argv[index + 1].startsWith('--'),
      `Unknown or empty option ${option}`
    )
    values[key] = argv[++index]
  }
  requireValue(
    NAMESPACE_PATTERN.test(values.namespace),
    'Invalid --namespace: 2–30 lowercase letters, digits or single hyphens, starting with a letter'
  )
  requireValue(!values.confirm || values.deleteData, '--confirm answers only --delete-data')
  return values
}

/**
 * The namespace's stacks in deletion order: Platform uses Foundation's exports and Edge's web ACL, so it goes
 * first; Edge's web ACL can go only once Platform's distribution no longer uses it. Never the CDK bootstrap
 * stack or another namespace's.
 */
export function removalStacks(namespace, region) {
  const names = stackNames(namespace)
  const markers = installationMarkers(namespace)
  return [
    { role: 'platform', name: names.platform, region, marker: markers.platform },
    { role: 'foundation', name: names.foundation, region, marker: markers.foundation },
    { role: 'edge', name: names.edge, region: 'us-east-1', marker: markers.edge },
  ]
}

/** Whether a stack's template is this namespace's installation stack: it declares the namespace's own name. */
export function ownsStack(template, marker) {
  return Object.values(template?.Resources ?? {}).some(
    (resource) => resource.Type === marker.type && resource.Properties?.[marker.property] === marker.value
  )
}

/**
 * The resources a stack keeps when it is deleted, as it recorded them: its template's resources with a retaining
 * deletion policy, with the physical IDs from the stack's resource list. One never created has no physical ID.
 */
export function retainedResources(stack, template, resources) {
  const physical = new Map(
    (resources ?? [])
      .filter((resource) => resource.PhysicalResourceId)
      .map((resource) => [resource.LogicalResourceId, resource.PhysicalResourceId])
  )
  return Object.entries(template?.Resources ?? {})
    .filter(([id, resource]) => RETAINED_ON_DELETE.has(resource.DeletionPolicy) && physical.has(id))
    .map(([logicalId, resource]) => ({
      stack: stack.name,
      region: stack.region,
      logicalId,
      type: resource.Type,
      physicalId: physical.get(logicalId),
    }))
}

/**
 * What a confirmed data deletion removes and keeps of the retained resources: only resources of stacks that are
 * deleted, and none a rule keeps. The removals come in `DELETABLE_TYPES` order.
 */
export function dataDeletions(retained, deletedStacks) {
  const remove = []
  const keep = []
  for (const resource of retained) {
    const reason = deletedStacks.has(resource.stack)
      ? keepReason(resource)
      : `${resource.stack} is not deleted yet`
    if (reason) keep.push({ ...resource, reason })
    else remove.push(resource)
  }
  remove.sort((a, b) => DELETABLE_TYPES.indexOf(a.type) - DELETABLE_TYPES.indexOf(b.type))
  return { remove, keep }
}

/** The data deletion goes ahead only when the operator typed the namespace exactly. */
export function confirmDeletion(namespace, answer) {
  requireValue(
    String(answer ?? '').trim() === namespace,
    `The data deletion was not confirmed with the namespace ${namespace}; nothing was deleted`
  )
}

/** Whether a stack status ends a deletion, and how. */
export function deletionOutcome(status) {
  if (status === 'DELETE_COMPLETE') return 'deleted'
  if (/_FAILED$/.test(status)) return 'failed'
  return 'running'
}
