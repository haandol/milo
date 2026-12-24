import * as cdk from 'aws-cdk-lib'
import * as cloudwatch from 'aws-cdk-lib/aws-cloudwatch'
import * as sns from 'aws-cdk-lib/aws-sns'
import { optionalEmail } from './contracts.js'

/**
 * Milo's own alarm metrics: the control service writes them as Embedded Metric Format lines in its Lambdas' logs,
 * in the installation's namespace under one installation dimension. They are the names `ALARM_METRICS` gives in
 * the core package.
 */
export const FACTORY_METRICS = {
  workInFlight: 'WorkInFlight',
  workProgressed: 'WorkProgressed',
  endsAwaitingConfirmation: 'EndsAwaitingConfirmation',
  infrastructureFailureStreak: 'InfrastructureFailureStreak',
  unansweredReadStops: 'UnansweredReadStops',
  canaryFailing: 'CanaryFailing',
  dailyTokens: 'DailyTokens',
  dailyTokenLimit: 'DailyTokenLimit',
} as const
export const FACTORY_DIMENSION = 'Installation'
export const factoryNamespace = (namespace: string) => `Milo/${namespace}`

/** What an alarm watches: one of the installation's resources, or Milo's own metrics. */
export type AlarmSource =
  'goApi' | 'dispatcher' | 'conductorStep' | 'conductorMachine' | 'dispatchSchedule' | 'factory'
export interface AlarmMeasure {
  /** The measure's name in the alarm's metric math; lowercase. */
  id: string
  source: AlarmSource
  metric: string
  statistic: 'Sum' | 'Maximum' | 'Minimum' | 'SampleCount'
}
export interface AlarmRule {
  description: string
  measures: readonly AlarmMeasure[]
  /** Metric math over the measures' ids, giving one value a period; absent when the alarm watches its one measure. */
  expression?: string
  periodSeconds: number
  evaluationPeriods: number
  datapointsToAlarm: number
  comparison: 'GreaterThanOrEqualToThreshold' | 'LessThanThreshold'
  threshold: number
  /** A period without data: nothing happened (`notBreaching`), nothing reported (`breaching`), or unknown (`missing`). */
  missingData: 'notBreaching' | 'breaching' | 'missing'
  /** Exists only while the dispatcher is enabled, since a paused dispatcher reports nothing on purpose. */
  whileDispatching?: boolean
  /** Exists only while a canary project is configured and the dispatcher, which writes its gauge, is enabled. */
  whileCanary?: boolean
}

/** A problem in two of the last three five-minute periods: a single transient period does not notify. */
const SUSTAINED = { periodSeconds: 300, evaluationPeriods: 3, datapointsToAlarm: 2 } as const
const AT_LEAST = 'GreaterThanOrEqualToThreshold'
const measure = (
  source: AlarmSource,
  metric: string,
  statistic: AlarmMeasure['statistic'] = 'Sum'
): readonly AlarmMeasure[] => [{ id: 'value', source, metric, statistic }]
/**
 * An alarm on one AWS service metric of the installation: sustained over two of three five-minute periods, at
 * `threshold` or more (one occurrence by default), and quiet without data, since such metrics report only what
 * happened.
 */
const platform = (
  description: string,
  source: AlarmSource,
  metric: string,
  statistic: AlarmMeasure['statistic'] = 'Sum',
  threshold = 1
): AlarmRule => ({
  description,
  measures: measure(source, metric, statistic),
  ...SUSTAINED,
  comparison: AT_LEAST,
  threshold,
  missingData: 'notBreaching',
})

/**
 * An alarm on the installation's daily token gauges: in one five-minute period, the tokens reached `share` of
 * the limit. A period without the gauges is unknown, as every gauge of the scheduled dispatcher pass.
 */
const dailyTokens = (description: string, share: number): AlarmRule => ({
  description,
  measures: [
    { id: 'tokens', source: 'factory', metric: FACTORY_METRICS.dailyTokens, statistic: 'Maximum' },
    { id: 'limit', source: 'factory', metric: FACTORY_METRICS.dailyTokenLimit, statistic: 'Maximum' },
  ],
  expression: share === 1 ? 'IF(tokens >= limit, 1, 0)' : `IF(tokens >= ${share} * limit, 1, 0)`,
  periodSeconds: 300,
  evaluationPeriods: 1,
  datapointsToAlarm: 1,
  comparison: AT_LEAST,
  threshold: 1,
  missingData: 'missing',
})

/**
 * Every alarm the installation creates, by the name its alarm takes after the namespace. Each notifies the alarm
 * topic when it starts and stops alarming. AWS service metrics report only what happened, so a period without
 * data is quiet; Milo's gauges are recorded every scheduled dispatcher pass, zero included, so a period without
 * them is unknown, and only the dispatcher's own silence alarms on it.
 */
export const ALARMS = {
  ConductorExecutionsFailed: platform(
    'Conductor executions failed; their runs wait for the dispatcher to give them a new conductor.',
    'conductorMachine',
    'ExecutionsFailed'
  ),
  ConductorExecutionsTimedOut: platform(
    'Conductor executions timed out; their runs wait for the dispatcher to give them a new conductor.',
    'conductorMachine',
    'ExecutionsTimedOut'
  ),
  ConductorExecutionsAborted: platform(
    'Conductor executions were aborted; Milo never stops one itself.',
    'conductorMachine',
    'ExecutionsAborted'
  ),
  DispatcherErrors: platform('Dispatcher passes failed.', 'dispatcher', 'Errors'),
  DispatcherThrottles: platform(
    'Dispatcher passes were throttled: a pass ran into the next scheduled one.',
    'dispatcher',
    'Throttles'
  ),
  DispatcherDuration: platform(
    'Dispatcher passes ran 270 seconds or longer, near their 300-second timeout.',
    'dispatcher',
    'Duration',
    'Maximum',
    270_000
  ),
  ConductorStepErrors: platform('Conductor steps failed.', 'conductorStep', 'Errors'),
  ConductorStepThrottles: platform('Conductor steps were throttled.', 'conductorStep', 'Throttles'),
  DispatchScheduleDropped: platform(
    'EventBridge Scheduler dropped invocations of the dispatcher schedule.',
    'dispatchSchedule',
    'InvocationDroppedCount'
  ),
  DispatchScheduleTargetErrors: platform(
    'EventBridge Scheduler could not invoke the dispatcher.',
    'dispatchSchedule',
    'TargetErrorCount'
  ),
  // The API, which serves every API path: a throttled request is refused like a failed one. A period
  // in which one of the two counts has no datapoint takes it as zero, so the other still counts alone.
  GoApiErrors: {
    description: 'Go API invocations failed or were throttled.',
    measures: [
      { id: 'errors', source: 'goApi', metric: 'Errors', statistic: 'Sum' },
      { id: 'throttles', source: 'goApi', metric: 'Throttles', statistic: 'Sum' },
    ],
    expression: 'FILL(errors, 0) + FILL(throttles, 0)',
    ...SUSTAINED,
    comparison: AT_LEAST,
    threshold: 1,
    missingData: 'notBreaching',
  },
  WorkWithoutProgress: {
    description: 'Work stayed in flight for 3 hours while no run ended and no Milo pull request merged.',
    measures: [
      { id: 'inflight', source: 'factory', metric: FACTORY_METRICS.workInFlight, statistic: 'Minimum' },
      { id: 'progressed', source: 'factory', metric: FACTORY_METRICS.workProgressed, statistic: 'Sum' },
    ],
    expression: 'IF(inflight > 0 AND progressed == 0, 1, 0)',
    periodSeconds: 900,
    evaluationPeriods: 12,
    datapointsToAlarm: 12,
    comparison: AT_LEAST,
    threshold: 1,
    missingData: 'missing',
  },
  EndsAwaitingConfirmation: {
    description:
      'A run end or a commit write has waited 15 minutes for confirmation; reads could not establish it, so an administrator may have to settle it.',
    measures: [
      {
        id: 'value',
        source: 'factory',
        metric: FACTORY_METRICS.endsAwaitingConfirmation,
        statistic: 'Minimum',
      },
    ],
    periodSeconds: 300,
    evaluationPeriods: 3,
    datapointsToAlarm: 3,
    comparison: AT_LEAST,
    threshold: 1,
    missingData: 'missing',
  },
  InfrastructureFailures: {
    description: 'A queued run failed on infrastructure 6 or more times in a row; it keeps retrying.',
    measures: [
      {
        id: 'value',
        source: 'factory',
        metric: FACTORY_METRICS.infrastructureFailureStreak,
        statistic: 'Maximum',
      },
    ],
    periodSeconds: 300,
    evaluationPeriods: 1,
    datapointsToAlarm: 1,
    comparison: AT_LEAST,
    threshold: 6,
    missingData: 'missing',
  },
  UnansweredReadStops: {
    description:
      'Conductor steps stopped 3 or more works within an hour because their status reads went unanswered.',
    measures: measure('factory', FACTORY_METRICS.unansweredReadStops),
    periodSeconds: 3600,
    evaluationPeriods: 1,
    datapointsToAlarm: 1,
    comparison: AT_LEAST,
    threshold: 3,
    missingData: 'notBreaching',
  },
  // The installation's tokens over the dispatcher's 24-hour window against its cap, both gauges of the same
  // pass: near it, and at it, when the dispatcher assigns no new work.
  DailyTokensNearLimit: dailyTokens(
    'The installation recorded 80% or more of its daily token limit within the last 24 hours.',
    0.8
  ),
  DailyTokensAtLimit: dailyTokens(
    'The installation recorded its daily token limit within the last 24 hours: the dispatcher assigns no new work until it drops.',
    1
  ),
  CanaryFailing: {
    description:
      "The latest factory canary failed, or today's canary could not start within 15 minutes of the UTC day.",
    measures: [
      { id: 'value', source: 'factory', metric: FACTORY_METRICS.canaryFailing, statistic: 'Maximum' },
    ],
    periodSeconds: 300,
    evaluationPeriods: 1,
    datapointsToAlarm: 1,
    comparison: AT_LEAST,
    threshold: 1,
    missingData: 'missing',
    whileCanary: true,
  },
  DispatcherSilent: {
    description:
      'No scheduled dispatcher pass recorded the alarm gauges for 15 minutes: the dispatcher stopped, or its metrics do not arrive.',
    measures: [
      { id: 'value', source: 'factory', metric: FACTORY_METRICS.workInFlight, statistic: 'SampleCount' },
    ],
    periodSeconds: 300,
    evaluationPeriods: 3,
    datapointsToAlarm: 3,
    comparison: 'LessThanThreshold',
    threshold: 1,
    missingData: 'breaching',
    whileDispatching: true,
  },
} as const satisfies Record<string, AlarmRule>

/** The resources the platform alarms watch, by the dimension value CloudWatch reports them under. */
export interface AlarmTargets {
  /** Function names. */
  goApi: string
  dispatcher: string
  conductorStep: string
  conductorMachineArn: string
  dispatchScheduleGroup: string
  /** The dispatcher's enabled condition, for alarms that only exist while it runs. */
  dispatching: cdk.CfnCondition
  /** A canary project is configured and the dispatcher runs, for the canary's alarm. */
  canaryWatched: cdk.CfnCondition
}

/**
 * The installation's alarm topic, an optional email subscription to it, and every alarm of `ALARMS`. Alarms are
 * evidence for operators: nothing in Milo reads them, so none starts, stops or gates work.
 */
export function alarms(
  stack: cdk.Stack,
  namespace: string,
  targets: AlarmTargets,
  options: { emulator?: boolean } = {}
) {
  const { parameter: email, given: subscribed } = optionalEmail(
    stack,
    'AlarmEmail',
    'Email that receives the alarm notifications once its owner confirms the subscription; empty subscribes nobody.'
  )
  // Alarm notifications carry alarm names, states and values only, so the topic uses no customer key, which
  // CloudWatch could not publish with unless it were granted.
  const topic = new sns.CfnTopic(stack, 'AlarmTopic', {
    topicName: `${namespace}-alarms`,
    displayName: `Milo alarms (${namespace})`,
  })
  const subscription = new sns.CfnSubscription(stack, 'AlarmEmailSubscription', {
    topicArn: topic.ref,
    protocol: 'email',
    endpoint: email.valueAsString,
  })
  subscription.cfnOptions.condition = subscribed
  const lambda = (name: string) => ({
    namespace: 'AWS/Lambda',
    dimensions: [{ name: 'FunctionName', value: name }],
  })
  const sources: Record<AlarmSource, { namespace: string; dimensions: { name: string; value: string }[] }> = {
    goApi: lambda(targets.goApi),
    dispatcher: lambda(targets.dispatcher),
    conductorStep: lambda(targets.conductorStep),
    conductorMachine: {
      namespace: 'AWS/States',
      dimensions: [{ name: 'StateMachineArn', value: targets.conductorMachineArn }],
    },
    dispatchSchedule: {
      namespace: 'AWS/Scheduler',
      dimensions: [{ name: 'ScheduleGroup', value: targets.dispatchScheduleGroup }],
    },
    factory: {
      namespace: factoryNamespace(namespace),
      dimensions: [{ name: FACTORY_DIMENSION, value: namespace }],
    },
  }
  for (const [key, rule] of Object.entries(ALARMS) as [string, AlarmRule][]) {
    // A local emulator has no metric math, so the alarms that need it are left out there and reported.
    if (options.emulator && rule.expression) continue
    const metric = (measure: AlarmMeasure) => ({ ...sources[measure.source], metricName: measure.metric })
    const [single] = rule.measures
    const watched: Partial<cloudwatch.CfnAlarmProps> = rule.expression
      ? {
          metrics: [
            ...rule.measures.map((measure) => ({
              id: measure.id,
              metricStat: { metric: metric(measure), period: rule.periodSeconds, stat: measure.statistic },
              returnData: false,
            })),
            { id: 'alarm', expression: rule.expression, label: key, returnData: true },
          ],
        }
      : { ...metric(single!), statistic: single!.statistic, period: rule.periodSeconds }
    const alarm = new cloudwatch.CfnAlarm(stack, `${key}Alarm`, {
      alarmName: `${namespace}-${key.replace(/[A-Z]/g, (letter, at: number) => (at ? '-' : '') + letter.toLowerCase())}`,
      alarmDescription: rule.description,
      ...watched,
      comparisonOperator: rule.comparison,
      threshold: rule.threshold,
      evaluationPeriods: rule.evaluationPeriods,
      datapointsToAlarm: rule.datapointsToAlarm,
      treatMissingData: rule.missingData,
      actionsEnabled: true,
      alarmActions: [topic.ref],
      okActions: [topic.ref],
    })
    if (rule.whileDispatching) alarm.cfnOptions.condition = targets.dispatching
    if (rule.whileCanary) alarm.cfnOptions.condition = targets.canaryWatched
  }
  return { topic }
}
