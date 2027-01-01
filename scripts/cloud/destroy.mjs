// One command removes a Milo installation of one namespace:
//   bun run cloud:destroy [--namespace <name>] [--delete-data [--confirm <name>]]
// It deletes the namespace's stacks: Platform, then Foundation in the operating Region (MILO_REGION, default
// Tokyo), then Edge in us-east-1. What the stacks retain stays, and the command lists what is left. With
// --delete-data, after the operator typed the namespace again (or gave it as --confirm), it also deletes the
// retained resources those stacks recorded as their own. It never deletes the CDK bootstrap stack, the
// Region's shared observability (aws/spans, Transaction Search, the Omni domain and space), what the setup
// plugin made in repository accounts (source roles, pull request CI), connected repositories or tickets, or
// anything of another namespace. A stack already deleted is read from CloudFormation's record of it (kept 90
// days), so a later --delete-data still finds what it retained.
import { createInterface } from 'node:readline/promises'
import { main, requireValue } from './common.mjs'
import { DEFAULT_REGION } from '../../packages/infra/src/config.ts'
import {
  confirmDeletion,
  dataDeletions,
  deletionOutcome,
  ownsStack,
  parseRemovalArguments,
  removalStacks,
  retainedResources,
} from './destroy/rules.mjs'
import { retainedTypes } from './destroy/resources.mjs'
import { clients, pause } from './deploy/shell.mjs'
import { templateOf } from './deploy/stacks.mjs'

/** Ask the operator on the terminal; an ended input answers nothing. */
async function ask(question) {
  const terminal = createInterface({ input: process.stdin, output: process.stdout })
  try {
    return await terminal.question(question)
  } catch {
    return ''
  } finally {
    terminal.close()
  }
}

/**
 * Remove the namespace's installation. `aws` fails on any error; `find` answers null for what does not exist.
 * Tests give stand-ins for the AWS calls, the prompt, the output and the wait.
 */
export async function destroy(
  argv,
  {
    aws,
    find,
    prompt = ask,
    write = (line) => process.stdout.write(line + '\n'),
    wait = pause,
    region = process.env.MILO_REGION ?? DEFAULT_REGION,
  } = clients()
) {
  const args = parseRemovalArguments(argv)
  const { namespace } = args
  const types = retainedTypes({ aws, find })

  // The live stack of that name, or else the last deleted one CloudFormation still records, and every earlier
  // deleted stack of that name, such as a first create that rolled back, whose retained resources stayed too. A
  // stack whose first change set never ran has no template and no resources: it retained nothing, and nothing shows
  // whose it is.
  const locate = async (stack) => {
    const live = (
      await find('cloudformation', 'describe-stacks', '--stack-name', stack.name, '--region', stack.region)
    )?.Stacks?.[0]
    const deleted = (
      (
        await aws(
          'cloudformation',
          'list-stacks',
          '--stack-status-filter',
          'DELETE_COMPLETE',
          '--region',
          stack.region
        )
      )?.StackSummaries ?? []
    )
      .filter((summary) => summary.StackName === stack.name)
      .sort((a, b) => String(b.DeletionTime).localeCompare(String(a.DeletionTime)))
      .map((summary) => summary.StackId)
    const records = deleted.map((id) => ({ id, status: 'DELETE_COMPLETE' }))
    if (live?.StackStatus === 'REVIEW_IN_PROGRESS')
      write(
        `${stack.name} in ${stack.region} has no resources, since its first change set never ran; it is left as it is. ` +
          `Continue it with bun run cloud:deploy, or delete it with aws cloudformation delete-stack --stack-name ${stack.name} --region ${stack.region}`
      )
    else if (live && live.StackStatus !== 'DELETE_COMPLETE')
      records.unshift({ id: live.StackId, status: live.StackStatus })
    for (const one of records) one.template = await templateOf(aws, one.id, stack.region)
    return records.filter((one) => one.template || one.status !== 'DELETE_COMPLETE')
  }

  // Everything is read before anything is deleted: a deleted stack's resource list is the only record of what
  // it retained.
  const found = []
  for (const stack of removalStacks(namespace, region)) {
    const [current, ...earlier] = await locate(stack)
    if (!current) continue
    requireValue(
      ownsStack(current.template, stack.marker),
      `${stack.name} in ${stack.region} is not the Milo installation of namespace ${namespace}; nothing was deleted`
    )
    const retained = []
    // An earlier stack of the name that was not this namespace's installation is none of its records.
    for (const { id, template } of [
      current,
      ...earlier.filter((one) => ownsStack(one.template, stack.marker)),
    ]) {
      const at = ['--stack-name', id, '--region', stack.region]
      const resources = (await aws('cloudformation', 'list-stack-resources', ...at)).StackResourceSummaries
      for (const resource of retainedResources(stack, template, resources))
        if (!retained.some((kept) => kept.type === resource.type && kept.physicalId === resource.physicalId))
          retained.push(resource)
    }
    found.push({ ...stack, id: current.id, status: current.status, retained })
  }
  requireValue(
    found.length > 0,
    `No Milo installation of namespace ${namespace} in ${region} or us-east-1; nothing was deleted`
  )
  // The Edge stack serves the namespace in every Region. Without this Region's own stacks, live or recently
  // deleted, the Region is likely wrong, and deleting Edge would break the installation that uses it.
  requireValue(
    found.some((stack) => stack.role !== 'edge'),
    `The namespace ${namespace} has no Platform or Foundation stack in ${region}, live or deleted in the last 90 days; ` +
      'check MILO_REGION. Its Edge stack is left as it is, and nothing was deleted'
  )
  write(
    `namespace ${namespace}, region ${region}: ${found.map((stack) => `${stack.name} (${stack.status})`).join(', ')}`
  )

  if (args.deleteData)
    confirmDeletion(
      namespace,
      args.confirm ||
        (await prompt(
          `Delete every resource ${namespace}'s stacks retained (canonical store, buckets, secrets, images, logs, user pool, Code Runtime, Lambda versions, roles)? Connected repositories, tickets and shared resources stay. Type the namespace to confirm: `
        ))
    )

  // Platform, Foundation, Edge, each to its end: Edge's web ACL can go once Platform's distribution is gone.
  const deleted = new Set(
    found.filter((stack) => stack.status === 'DELETE_COMPLETE').map((stack) => stack.name)
  )
  for (const stack of found) {
    if (deleted.has(stack.name)) continue
    const at = ['--stack-name', stack.id, '--region', stack.region]
    await aws('cloudformation', 'delete-stack', ...at)
    for (;;) {
      await wait(10_000)
      const state = (await aws('cloudformation', 'describe-stacks', ...at)).Stacks[0]
      const outcome = deletionOutcome(state.StackStatus)
      if (outcome === 'running') continue
      if (outcome === 'deleted') {
        deleted.add(stack.name)
        write(`${stack.name}: deleted`)
        break
      }
      throw new Error(
        `${stack.name} ended ${state.StackStatus}: ${state.StackStatusReason ?? ''}; the stacks after it were left in place`
      )
    }
  }

  const retained = found.flatMap((stack) => stack.retained)
  const { remove, keep } = args.deleteData
    ? dataDeletions(retained, deleted)
    : { remove: [], keep: retained.map((resource) => ({ ...resource, reason: null })) }
  const removed = []
  // A deletion these credentials may not make (an IAM role without iam:DeleteRole, say) is listed with the
  // resources left, and the rest still go; the command then ends as failed.
  const refused = []
  for (const resource of remove) {
    const type = types[resource.type]
    if (!(await type.exists(resource.physicalId, resource.region))) continue
    try {
      await type.remove(resource.physicalId, resource.region)
    } catch {
      refused.push({
        ...resource,
        reason: 'its deletion was refused or failed; see the AWS CLI message above',
      })
      continue
    }
    removed.push(resource.physicalId)
    write(`deleted ${resource.type} ${resource.physicalId} (${resource.stack})`)
  }
  keep.push(...refused)

  // What stays: every retained resource that still exists, and why when a data deletion kept it.
  const left = []
  for (const resource of keep)
    if (!types[resource.type] || (await types[resource.type].exists(resource.physicalId, resource.region)))
      left.push(resource)
  write(left.length ? 'retained resources left:' : 'no retained resources are left')
  for (const resource of left)
    write(
      `  ${resource.type} ${resource.physicalId} (${resource.stack}, ${resource.region})${resource.reason ? `: ${resource.reason}` : ''}`
    )
  if (!args.deleteData && left.length)
    write(`Delete them with bun run cloud:destroy --namespace ${namespace} --delete-data`)
  requireValue(
    refused.length === 0,
    `${refused.length} retained resource(s) could not be deleted with these credentials; they are listed above`
  )
  return { deleted: [...deleted], removed, left }
}

main(import.meta.url, destroy)
