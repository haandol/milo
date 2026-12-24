// Deploying one stack through a change set that is refused when it would lose data, and reading its outputs.
import { requireValue } from '../common.mjs'
import { ROLLBACK_MONITORING_MINUTES } from '../../../packages/infra/src/config.ts'
import {
  changeSetOutcome,
  dataLosses,
  deployedSince,
  retainedIds,
  rollbackOptions,
  stackOutcome,
  stackParameters,
} from './rules.mjs'
import { pause } from './shell.mjs'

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
  /** A deployed stack's template; a failed read throws. */
  const template = async (stack, region) => {
    const body = (await aws('cloudformation', 'get-template', '--stack-name', stack, '--region', region))
      .TemplateBody
    return typeof body === 'string' ? JSON.parse(body) : body
  }

  const resource = async (stack, region, id) =>
    (
      await aws(
        'cloudformation',
        'describe-stack-resource',
        '--stack-name',
        stack,
        '--logical-resource-id',
        id,
        '--region',
        region
      )
    ).StackResourceDetail

  /**
   * Create a change set from the synthesized assembly, refuse one that loses data, then execute it and wait.
   * `triggers` (`rollbackTriggers`) are the alarms CloudFormation rolls the update back on, during it and for
   * the monitoring time after it; absent, the stack's rollback configuration is left as it is. `whenDeployed`
   * runs once with the physical ID of its `resource` as soon as the operation has deployed that resource, while
   * the triggers are still watched, or after the stack when the operation did not change it.
   */
  const deploy = async (stack, region, parameters = {}, { triggers, whenDeployed } = {}) => {
    let settled = !whenDeployed
    const settle = async (detail) => {
      if (settled) return
      settled = true
      await whenDeployed.run(
        (detail ?? (await resource(stack, region, whenDeployed.resource))).PhysicalResourceId
      )
    }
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
      await settle()
      return
    }
    requireValue(
      outcome === 'changes',
      `${stack}: the change set ${name} is ${changeSet?.Status ?? 'unreadable'}` +
        `${changeSet?.StatusReason ? ` (${changeSet.StatusReason})` : ''}, so it was not executed`
    )
    const losses = dataLosses(changeSet.Changes ?? [], {
      deployedRetained: retainedIds(await template(stack, region).catch(() => null)),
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
      if (outcome === 'running' && !settled) {
        // A new stack's resource does not exist until CloudFormation reaches it.
        const detail = await resource(stack, region, whenDeployed.resource).catch(() => null)
        if (deployedSince(detail, state)) await settle(detail)
      }
      if (outcome === 'rolling back') reason ??= state.StackStatusReason
      if (outcome === 'rolled back') throw await rolledBack(stack, region, triggers, reason)
      requireValue(
        outcome !== 'failed',
        `${stack} ended ${state.StackStatus}: ${state.StackStatusReason ?? ''}`
      )
      requireValue(Date.now() < deadline, `${stack} is still ${state.StackStatus} after an hour`)
    }
    await settle()
    if (triggers?.length)
      write(
        `${stack}: no rollback trigger alarmed during the update or the ${ROLLBACK_MONITORING_MINUTES} minutes after it\n`
      )
    write(`${stack}: deployed (${elapsed()})\n`)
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

  /** A stack's deployed parameters by key, or null before its first deployment. */
  const parameters = async (stack, region) => {
    try {
      return parametersOf(await describe(stack, region))
    } catch {
      return null
    }
  }

  /** A stack's outputs and deployed parameters (null without any) from one read; a failed read throws. */
  const state = async (stack, region) => {
    const described = await describe(stack, region)
    return { outputs: outputsOf(described), parameters: parametersOf(described) }
  }

  return { deploy, outputs, parameters, state, template }
}
