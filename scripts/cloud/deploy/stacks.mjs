// Deploying one stack through a change set that is refused when it would lose data, and reading its outputs.
import { requireValue } from '../common.mjs'
import { ROLLBACK_MONITORING_MINUTES } from '../../../packages/infra/src/config.ts'
import {
  changeSetOutcome,
  dataLosses,
  retainedIds,
  rollbackOptions,
  stackOutcome,
  stackParameters,
} from './rules.mjs'
import { pause } from './shell.mjs'

/**
 * A stack's template, or null for a stack whose first change set never ran: CloudFormation answers an empty body for
 * it. A failed read throws.
 */
export async function templateOf(aws, stack, region) {
  const at = ['--stack-name', stack, '--region', region]
  const body = (await aws('cloudformation', 'get-template', ...at)).TemplateBody
  return typeof body === 'string' && body ? JSON.parse(body) : body || null
}

/**
 * `app` is the synthesized assembly the stacks deploy from (the CDK package's `cdk.out` by default); `wait` and
 * `write` are the pause between status reads and the command's output; tests replace them.
 */
export function stacks({
  aws,
  cdk,
  revision,
  elapsed,
  app = 'cdk.out',
  wait = pause,
  write = (text) => process.stdout.write(text),
}) {
  /**
   * Create a change set from the synthesized assembly, refuse one that loses data, then execute it and wait.
   * `triggers` (`rollbackTriggers`) are the alarms CloudFormation rolls the update back on, during it and for
   * the monitoring time after it; absent, the stack's rollback configuration is left as it is.
   */
  const deploy = async (stack, region, parameters = {}, { triggers } = {}) => {
    const name = `milo-${revision.slice(0, 7)}-${Date.now()}`
    const flags = Object.entries(parameters).flatMap(([key, value]) => ['--parameters', `${key}=${value}`])
    await cdk(
      'deploy',
      stack,
      '--app',
      app,
      '-e',
      '--no-execute',
      '--change-set-name',
      name,
      '--require-approval',
      'never',
      ...flags,
      ...(triggers ? rollbackOptions(triggers) : [])
    )
    // Only CloudFormation's no-changes answer means no changes. A read that fails, after the AWS CLI's own
    // retries of throttling, and a change set in any other state stop the deployment before anything runs.
    let changeSet
    try {
      changeSet = await aws(
        'cloudformation',
        'describe-change-set',
        '--stack-name',
        stack,
        '--change-set-name',
        name,
        '--region',
        region
      )
    } catch (error) {
      throw new Error(
        `${stack}: the change set ${name} could not be read, so it was not executed. Check the AWS CLI error ` +
          'above, such as a missing cloudformation:DescribeChangeSet permission or throttling that outlasted ' +
          'its retries, and run the command again.',
        { cause: error }
      )
    }
    const outcome = changeSetOutcome(changeSet)
    if (outcome === 'none') {
      write(`${stack}: no changes (${changeSet.StatusReason})\n`)
      return
    }
    requireValue(
      outcome === 'changes',
      `${stack}: the change set ${name} is ${changeSet?.Status ?? 'unreadable'}` +
        `${changeSet?.StatusReason ? ` (${changeSet.StatusReason})` : ''}, so it was not executed`
    )
    const losses = dataLosses(changeSet.Changes ?? [], {
      deployedRetained: retainedIds(await templateOf(aws, stack, region).catch(() => null)),
    })
    requireValue(
      losses.length === 0,
      `${stack} would lose retained data; nothing was executed:\n  ${losses.join('\n  ')}`
    )
    await aws(
      'cloudformation',
      'execute-change-set',
      '--stack-name',
      stack,
      '--change-set-name',
      name,
      '--region',
      region
    )
    // The stack's own status decides the outcome, for a new stack and an update alike.
    const deadline = Date.now() + 60 * 60_000
    let reason
    for (;;) {
      await wait(5_000)
      const state = (
        await aws('cloudformation', 'describe-stacks', '--stack-name', stack, '--region', region)
      ).Stacks[0]
      const outcome = stackOutcome(state.StackStatus)
      if (outcome === 'succeeded') break
      if (outcome === 'rolling back') reason ??= state.StackStatusReason
      if (outcome === 'rolled back')
        throw await rolledBack(stack, region, triggers, reason ?? (await rollbackReason(stack, region)))
      requireValue(
        outcome !== 'failed',
        `${stack} ended ${state.StackStatus}: ${state.StackStatusReason ?? ''}`
      )
      requireValue(Date.now() < deadline, `${stack} is still ${state.StackStatus} after an hour`)
    }
    if (triggers?.length)
      write(
        `${stack}: no rollback trigger alarmed during the update or the ${ROLLBACK_MONITORING_MINUTES} minutes after it\n`
      )
    write(`${stack}: deployed (${elapsed()})\n`)
  }

  /**
   * Why CloudFormation began to roll the last update back, from the stack's events: its status says so only while it
   * rolls back, which can be over between two reads, and by then the alarm can be back to OK.
   */
  const rollbackReason = async (stack, region) => {
    const at = ['--stack-name', stack, '--region', region, '--max-items', '500']
    const read = await aws('cloudformation', 'describe-stack-events', ...at).catch(() => null)
    return read?.StackEvents?.find(
      (event) => event.LogicalResourceId === stack && event.ResourceStatus === 'UPDATE_ROLLBACK_IN_PROGRESS'
    )?.ResourceStatusReason
  }

  /** The error that reports an update CloudFormation rolled back, naming the rollback triggers in ALARM. */
  const rolledBack = async (stack, region, triggers, reason) => {
    const names = (triggers ?? []).map((trigger) => trigger.name)
    const alarming = names.length
      ? (
          (await aws('cloudwatch', 'describe-alarms', '--alarm-names', ...names, '--region', region))
            .MetricAlarms ?? []
        )
          .filter((alarm) => alarm.StateValue === 'ALARM')
          .map((alarm) => alarm.AlarmName)
      : []
    return new Error(
      `${stack} was rolled back to its previous deployment, which runs again; this update did not take effect.` +
        (alarming.length ? ` Rollback trigger in ALARM: ${alarming.join(', ')}.` : '') +
        (reason ? ` CloudFormation: ${reason}` : '')
    )
  }

  const describe = async (stack, region) =>
    (await aws('cloudformation', 'describe-stacks', '--stack-name', stack, '--region', region)).Stacks[0]

  const outputsOf = (described) =>
    Object.fromEntries((described.Outputs ?? []).map((output) => [output.OutputKey, output.OutputValue]))
  const parametersOf = (described) => (described?.Parameters ? stackParameters(described) : null)

  /** A stack's outputs by key. */
  const outputs = async (stack, region) => outputsOf(await describe(stack, region))

  /** A stack's outputs and deployed parameters (null without any) from one read; a failed read throws. */
  const state = async (stack, region) => {
    const described = await describe(stack, region)
    return { outputs: outputsOf(described), parameters: parametersOf(described) }
  }

  return { deploy, outputs, state }
}
